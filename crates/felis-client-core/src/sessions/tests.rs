use felis_protocol::limits::{MAX_PASTE_BYTES, MAX_SEND_STEPS};
use felis_protocol::messages::{
    InputMods, Key, KeyEventKind, KeyLocation, MouseAction, MouseButton, MouseEvent, NamedKey,
    SendStep,
};

use super::*;
use crate::keymap::Chord;

fn chord(spell: &str) -> Chord {
    spell.parse().expect("chord")
}

fn click(action: MouseAction) -> MouseEvent {
    MouseEvent {
        button: Some(MouseButton::Left),
        action,
        mods: InputMods::empty(),
        x: 4,
        y: 5,
        px: 0,
        py: 0,
    }
}

fn tagged(tags: &[&str]) -> SessionInfo {
    SessionInfo {
        tags: tags.iter().map(|t| (*t).to_owned()).collect(),
        ..crate::test_support::session_info(1)
    }
}

#[test]
fn an_empty_tag_filter_passes_every_session() {
    assert!(has_any_tag(&tagged(&[]), &[]));
    assert!(has_any_tag(&tagged(&["work"]), &[]));
}

#[test]
fn a_tag_filter_passes_a_session_carrying_any_of_its_tags() {
    let filter = ["work".to_owned(), "agent".to_owned()];
    assert!(has_any_tag(&tagged(&["agent"]), &filter));
    assert!(!has_any_tag(&tagged(&["personal"]), &filter));
    assert!(!has_any_tag(&tagged(&[]), &filter));
}

/// Malformed input is the caller's error, never the daemon's `NoMatch`.
#[tokio::test]
async fn a_malformed_prefix_is_refused_before_anything_is_sent() {
    let (client, _peer) = tokio::io::duplex(1024);
    let (read, write) = tokio::io::split(client);
    let mut conn = Connection::from_halves(
        felis_transport::FrameReader::new(read),
        felis_transport::FrameWriter::at_build_minor(write),
        felis_protocol::ConnectionMode::Ops,
    );
    for prefix in ["", "xyz", &"a".repeat(33)] {
        assert!(
            matches!(
                resolve(&mut conn, prefix).await,
                Err(Error::InvalidPrefix(_))
            ),
            "{prefix:?}"
        );
    }
}

/// The composed text is present only where a real keyboard would
/// deliver one: under Ctrl / Alt / Super the encoder derives the bytes.
#[test]
fn a_chord_becomes_the_key_event_a_keystroke_would() {
    let up = key_event(&chord("up"));
    assert_eq!(up.key, Key::Named(NamedKey::ArrowUp));
    assert_eq!(up.text, None);
    assert_eq!(up.kind, KeyEventKind::Press);
    assert_eq!(up.location, KeyLocation::Standard);

    let plain = key_event(&chord("a"));
    assert_eq!(plain.key, Key::Character("a".into()));
    assert_eq!(plain.text.as_deref(), Some("a"));

    let ctrl_c = key_event(&chord("ctrl+c"));
    assert_eq!(ctrl_c.key, Key::Character("c".into()));
    assert_eq!(ctrl_c.text, None);
    assert!(ctrl_c.mods.control_key());
}

#[test]
fn a_shifted_letter_chord_sends_the_uppercase_letter() {
    for spell in ["A", "shift+A", "shift+a"] {
        let shifted = key_event(&chord(spell));
        assert_eq!(shifted.key, Key::Character("A".into()), "{spell}");
        assert_eq!(shifted.text.as_deref(), Some("A"), "{spell}");
        assert!(shifted.mods.shift_key(), "{spell}");
    }

    let ctrl_shift = key_event(&chord("ctrl+shift+a"));
    assert_eq!(ctrl_shift.key, Key::Character("A".into()));
    assert_eq!(ctrl_shift.text, None);

    assert_eq!(key_event(&chord("shift+1")).key, Key::Character("1".into()));
}

#[test]
fn a_plan_keeps_the_payload_first_and_each_argument_in_order() {
    let mut plan = SendPlan::new(b"x".to_vec(), PayloadKind::Paste).unwrap();
    plan.key(&chord("enter")).unwrap();
    plan.mouse([click(MouseAction::Press), click(MouseAction::Release)])
        .unwrap();

    let (steps, origins) = plan.into_parts();
    assert_eq!(steps[0], SendStep::Paste(b"x".to_vec()));
    assert_eq!(steps[1], SendStep::Key(key_event(&chord("enter"))));
    assert_eq!(steps.len(), 4, "the paste, the key, the press, the release");
    assert_eq!(
        origins,
        [
            StepOrigin::Payload,
            StepOrigin::Arg(0),
            StepOrigin::Arg(1),
            StepOrigin::Arg(1),
        ]
    );
}

#[test]
fn an_empty_payload_adds_no_step() {
    assert!(
        SendPlan::new(Vec::new(), PayloadKind::Raw)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_payload_past_its_limit_is_refused_before_any_dial() {
    let len = MAX_PASTE_BYTES + 1;
    assert_eq!(
        SendPlan::new(vec![b'x'; len], PayloadKind::Paste),
        Err(PlanError::PayloadOverLimit {
            kind: PayloadKind::Paste,
            len,
            limit: MAX_PASTE_BYTES,
        })
    );
}

#[test]
fn steps_past_the_daemon_limit_are_refused() {
    let mut plan = SendPlan::default();
    for _ in 0..MAX_SEND_STEPS {
        plan.key(&chord("a")).unwrap();
    }
    assert_eq!(
        plan.key(&chord("a")),
        Err(PlanError::TooManySteps {
            steps: MAX_SEND_STEPS + 1,
            limit: MAX_SEND_STEPS,
        })
    );
    let before = plan.clone();
    assert!(plan.mouse([click(MouseAction::Press)]).is_err());
    assert_eq!(plan, before, "a refused argument leaves the plan as it was");
}

/// The daemon names a refused step by its wire index; the refusal names
/// the argument it came from, a click's release included.
#[test]
fn a_refused_step_names_the_argument_it_came_from() {
    let origins = [StepOrigin::Payload, StepOrigin::Arg(0), StepOrigin::Arg(0)];
    let refused = |step| {
        sent(
            SendOutcome::Refused {
                reason: SendRefusal::Unreported,
                step,
                detail: "no mouse reporting".into(),
            },
            "1a",
            &origins,
        )
    };
    for (step, origin) in [
        (Some(2), Some(StepOrigin::Arg(0))),
        (Some(0), Some(StepOrigin::Payload)),
        (Some(9), None),
        (None, None),
    ] {
        match refused(step) {
            Err(Error::Refused { origin: got, .. }) => assert_eq!(got, origin, "{step:?}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}

#[cfg(all(unix, feature = "daemon-tests"))]
mod daemon {
    use std::time::Duration;

    use felis_protocol::SessionHex;
    use felis_protocol::messages::{RegionSource, SearchOptions, SearchSource, SpawnArgs};

    use super::*;
    use crate::connector::{Offer, connect};
    use crate::test_support::daemon_running;

    /// Prints a line, then marks the end of a command with exit code 7
    /// once a line of input arrives.
    const SCRIPT: &str = "printf 'hello sessions\\n'; read line; \
                          printf '\\033]133;D;7\\007'; read rest";

    async fn session(conn: &mut Connection) -> String {
        let id = conn.spawn_session(SpawnArgs::default()).await.unwrap().id;
        SessionHex(id).to_string()
    }

    async fn until_captured(conn: &mut Connection, prefix: &str, needle: &str) -> Capture {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let options = CaptureOptions {
                source: RegionSource::Visible,
                ansi: false,
                max_rows: None,
            };
            let capture = capture(conn, prefix, options).await.unwrap();
            if capture.rows.iter().any(|row| row.text.contains(needle)) {
                return capture;
            }
            assert!(
                Instant::now() < deadline,
                "{needle:?} never reached the screen"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_headless_client_resolves_captures_searches_and_waits() {
        let (_tmp, path, server) = daemon_running(SCRIPT).await;
        let mut conn = connect(&path, Offer::ops()).await.unwrap();
        let prefix = session(&mut conn).await;

        let resolved = resolve(&mut conn, &prefix[..8]).await.unwrap();
        assert_eq!(SessionHex(resolved.session.id).to_string(), prefix);

        let captured = until_captured(&mut conn, &prefix, "hello sessions").await;
        assert_eq!(captured.failed, None);

        let mut search = search(
            &mut conn,
            &prefix,
            "hello".into(),
            SearchOptions::default(),
            SearchSource::Visible,
        )
        .await
        .unwrap();
        let mut matches = 0;
        while search.next().await.unwrap().is_some() {
            matches += 1;
        }
        assert_eq!((matches, search.count()), (1, Some(1)));

        let mut plan = SendPlan::new(b"go".to_vec(), PayloadKind::Paste).unwrap();
        plan.key(&chord("enter")).unwrap();
        let deadline = Some(Instant::now() + Duration::from_secs(10));
        let end = send_and_wait(&mut conn, &prefix, plan, deadline)
            .await
            .unwrap();
        assert_eq!(
            end,
            WaitEnd::Completed {
                id: resolved.session.id,
                exit_code: Some(7),
            }
        );

        server.abort();
    }

    /// The refusal's terminal is read before the refusal returns, so
    /// the stream does not stay open on the connection.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connection_runs_another_stream_verb_after_a_refused_wait() {
        let (_tmp, path, server) = daemon_running(SCRIPT).await;
        let mut conn = connect(&path, Offer::ops()).await.unwrap();
        let prefix = session(&mut conn).await;

        let plan = SendPlan::new(b"x".to_vec(), PayloadKind::Paste).unwrap();
        let deadline = Some(Instant::now() + Duration::from_secs(10));
        assert!(matches!(
            send_and_wait(&mut conn, "ffff", plan, deadline).await,
            Err(Error::Prefix(SessionPrefixError::NoMatch { .. }))
        ));
        until_captured(&mut conn, &prefix, "hello sessions").await;

        server.abort();
    }

    /// A drain would otherwise have to drop the other stream's events.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_verb_refuses_a_connection_with_another_stream_open() {
        let (_tmp, path, server) = daemon_running(SCRIPT).await;
        let mut conn = connect(&path, Offer::ops()).await.unwrap();
        let prefix = session(&mut conn).await;
        let id = resolve(&mut conn, &prefix).await.unwrap().session.id;
        conn.open_session_stream(&SearchToDaemonMsg::Query {
            query: "hello".into(),
            options: SearchOptions::default(),
            source: SearchSource::Visible,
            session: Some(id),
        })
        .await
        .unwrap();

        let options = CaptureOptions {
            source: RegionSource::Visible,
            ansi: false,
            max_rows: None,
        };
        assert!(matches!(
            capture(&mut conn, &prefix, options).await,
            Err(Error::Shared)
        ));

        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_prefix_naming_no_session_is_a_prefix_error() {
        let (_tmp, path, server) = daemon_running(SCRIPT).await;
        let mut conn = connect(&path, Offer::ops()).await.unwrap();

        let empty = SendPlan::default();
        assert!(matches!(
            send(&mut conn, "ffff", empty).await,
            Err(Error::Prefix(SessionPrefixError::NoMatch { .. }))
        ));

        server.abort();
    }
}
