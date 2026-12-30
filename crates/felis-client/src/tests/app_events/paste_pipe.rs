use super::*;

/// The boundary of the window's paste admission (REQ-105a), which every
/// producer of an `InputMsg::Paste` shares: the clipboard, a file drop,
/// and the pipe chord's `paste` sink, whose region the daemon admits up
/// to twice `MAX_PASTE_BYTES`, so it is the one that can reach the cap
/// without a human holding a 16 MiB clipboard.
#[test]
fn a_paste_at_the_limit_is_admitted_and_one_past_it_names_its_size() {
    use felis_protocol::messages::MAX_PASTE_BYTES;

    assert_eq!(app_methods::paste_refusal(MAX_PASTE_BYTES), None);
    let notice =
        app_methods::paste_refusal(MAX_PASTE_BYTES + 1).expect("one byte past the cap is refused");
    assert!(
        notice.contains(&(MAX_PASTE_BYTES + 1).to_string())
            && notice.contains(&MAX_PASTE_BYTES.to_string()),
        "the notice names both numbers, got {notice}",
    );
}

fn press(key: PressedKey, text: Option<&str>, mods: Modifiers) -> KeyPress {
    KeyPress {
        physical: winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::KeyA),
        key,
        text: text.map(str::to_owned),
        mods,
        kind: felis_client_core::protocol::KeyEventKind::Press,
        synthetic: false,
        location: felis_client_core::protocol::KeyLocation::Standard,
        unshifted: None,
        base_layout: None,
    }
}

/// Pins `key_input`'s snap rule at the window: Cmd alone must not
/// drop a scrolled-back view before Cmd+C can copy from it, and the
/// next typed key must.
#[test]
fn a_bare_modifier_keeps_the_scrollback_view_and_a_typed_key_leaves_it() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    harness.app.effective_minor = felis_protocol::preface::PROTOCOL_MINOR;
    let live = harness.app.conn_gen;
    harness.app.on_app_event(AppEvent::GridFrame {
        msg: GridMsg::ViewportState {
            lines_from_bottom: 5,
            max: 100,
            anchor: None,
        },
        conn_gen: live,
    });
    assert!(!harness.app.viewport_live());
    harness.sent();

    let cmd = press(
        PressedKey::Modifier(felis_client_core::NamedKey::Super),
        None,
        Modifiers::SUPER,
    );
    harness.app.on_window_input(WindowInput::Key(cmd.clone()));
    assert_eq!(
        harness.sent(),
        vec![input_frame(&InputMsg::Key(cmd.to_wire()))]
    );

    let a = press(
        PressedKey::Character("a".into()),
        Some("a"),
        Modifiers::empty(),
    );
    harness.app.on_window_input(WindowInput::Key(a.clone()));
    assert_eq!(
        harness.sent(),
        vec![
            input_frame(&InputMsg::Viewport {
                lines_from_bottom: 0,
                anchor: None,
            }),
            input_frame(&InputMsg::Key(a.to_wire())),
        ]
    );
}

/// A daemon that predates a key's name would refuse the frame, so the
/// key reaches it as one with no encoding of its own.
#[test]
fn a_key_an_older_daemon_cannot_name_goes_out_as_other() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    harness.app.effective_minor = 4;
    let menu = press(
        PressedKey::Named(felis_client_core::NamedKey::Menu),
        None,
        Modifiers::empty(),
    );
    harness.app.on_window_input(WindowInput::Key(menu.clone()));
    let mut expected = menu.to_wire();
    expected.key = felis_client_core::protocol::Key::Other;
    assert_eq!(harness.sent(), vec![input_frame(&InputMsg::Key(expected))]);
}

fn released(press: &KeyPress) -> KeyPress {
    KeyPress {
        text: None,
        kind: felis_client_core::protocol::KeyEventKind::Release,
        ..press.clone()
    }
}

#[test]
fn the_program_hears_no_release_of_a_key_the_window_took() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    harness.app.effective_minor = felis_protocol::preface::PROTOCOL_MINOR;
    let ctrl_shift = Modifiers::CONTROL | Modifiers::SHIFT;
    let find = press(PressedKey::Character("F".into()), None, ctrl_shift);
    let letter = press(
        PressedKey::Character("x".into()),
        Some("x"),
        Modifiers::empty(),
    );
    let escape = press(
        PressedKey::Named(felis_client_core::NamedKey::Escape),
        None,
        Modifiers::empty(),
    );
    // The chord's Shift goes up before its letter does.
    let find_up = KeyPress {
        key: PressedKey::Character("f".into()),
        mods: Modifiers::empty(),
        ..released(&find)
    };
    for (down, up) in [
        (find, find_up),
        (letter.clone(), released(&letter)),
        (escape.clone(), released(&escape)),
    ] {
        harness.app.on_window_input(WindowInput::Key(down));
        harness.sent();
        harness.app.on_window_input(WindowInput::Key(up));
        assert_eq!(harness.sent(), vec![]);
    }

    harness
        .app
        .on_window_input(WindowInput::Key(letter.clone()));
    let up = released(&letter);
    harness.app.on_window_input(WindowInput::Key(up.clone()));
    assert_eq!(
        harness.sent(),
        [letter, up]
            .map(|key| input_frame(&InputMsg::Key(key.to_wire())))
            .to_vec(),
    );
}

#[test]
fn a_held_key_stays_with_whoever_took_its_press() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    harness.app.effective_minor = felis_protocol::preface::PROTOCOL_MINOR;
    let letter = press(
        PressedKey::Character("x".into()),
        Some("x"),
        Modifiers::empty(),
    );
    let repeat = KeyPress {
        kind: felis_client_core::protocol::KeyEventKind::Repeat,
        ..letter.clone()
    };
    let up = released(&letter);
    let forwarded = |key: &KeyPress| vec![input_frame(&InputMsg::Key(key.to_wire()))];
    let key = |harness: &mut AppHarness, key: &KeyPress| {
        harness.app.on_window_input(WindowInput::Key(key.clone()));
        harness.sent()
    };

    assert_eq!(key(&mut harness, &letter), forwarded(&letter));
    harness.app.ferry_paste(b"ls\n");
    assert_eq!(key(&mut harness, &repeat), vec![], "the bar took it");
    assert_eq!(key(&mut harness, &up), forwarded(&up));

    harness.app.ferry_paste(b"ls\n");
    assert_eq!(key(&mut harness, &letter), vec![], "it closed the bar");
    assert_eq!(key(&mut harness, &repeat), vec![]);
    harness.app.on_window_input(WindowInput::Focused(false));
    harness.app.on_window_input(WindowInput::Focused(true));
    harness.sent();
    assert_eq!(key(&mut harness, &up), vec![]);
}

/// Pins the confirmation bar's key contract (docs/explanation/input.md
/// "Confirmation bar"): Shift on the way to `Y` leaves the question
/// open, and `Y` sends the paste it held.
#[test]
fn a_held_paste_waits_through_a_bare_modifier_and_goes_out_on_yes() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    let paste = b"rm -rf build\n".to_vec();

    harness.app.ferry_paste(&paste);
    assert!(harness.app.pending_confirm.is_some());
    assert!(
        harness.sent().is_empty(),
        "nothing goes out before the answer"
    );

    let shift = press(
        PressedKey::Modifier(felis_client_core::NamedKey::Shift),
        None,
        Modifiers::SHIFT,
    );
    harness.app.on_window_input(WindowInput::Key(shift));
    assert!(harness.app.pending_confirm.is_some());
    assert!(harness.sent().is_empty(), "the modifier is not forwarded");

    let yes = press(
        PressedKey::Character("Y".into()),
        Some("Y"),
        Modifiers::SHIFT,
    );
    harness.app.on_window_input(WindowInput::Key(yes));
    assert!(harness.app.pending_confirm.is_none());
    assert_eq!(harness.sent(), vec![input_frame(&InputMsg::Paste(paste))]);
}

/// The other half of the contract: any key but a bare modifier
/// answers, a dead key and an unbound named key included, and the
/// answering key is consumed rather than typed.
#[test]
fn a_dead_key_or_an_unbound_key_cancels_a_held_paste() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    for answer in [
        press(PressedKey::Other, None, Modifiers::empty()),
        press(
            PressedKey::Named(felis_client_core::NamedKey::Escape),
            None,
            Modifiers::empty(),
        ),
    ] {
        harness.app.ferry_paste(b"make\n");
        assert!(harness.app.pending_confirm.is_some());

        harness
            .app
            .on_window_input(WindowInput::Key(answer.clone()));
        assert!(harness.app.pending_confirm.is_none(), "{answer:?} answers");
        assert!(
            harness.sent().is_empty(),
            "{answer:?} cancels and is consumed"
        );
    }
}

#[test]
fn a_pipe_paste_sink_holds_control_bytes_for_confirmation_like_ctrl_v() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    let live = ViewportPosition {
        offset: 0,
        anchor: None,
    };

    harness
        .app
        .finish_pipe(b"rm -rf build\n", None, PipeTarget::Paste, live);
    assert!(harness.app.pending_confirm.is_some());
    assert!(
        harness.sent().is_empty(),
        "nothing goes out before the answer"
    );
    harness.app.pending_confirm = None;

    harness
        .app
        .finish_pipe(b"make", None, PipeTarget::Paste, live);
    assert!(harness.app.pending_confirm.is_none());
    assert_eq!(
        harness.sent(),
        vec![input_frame(&InputMsg::Paste(b"make".to_vec()))]
    );

    let conn_gen = harness.app.conn_gen;
    harness.app.on_app_event(AppEvent::GridFrame {
        msg: mode_flags(true, false, felis_client_core::protocol::MouseProtocol::Off),
        conn_gen,
    });
    harness
        .app
        .finish_pipe(b"rm -rf build\n", None, PipeTarget::Paste, live);
    assert!(
        harness.app.pending_confirm.is_none(),
        "bracketed paste frames the line break, so nothing to confirm"
    );
    assert_eq!(
        harness.sent(),
        vec![input_frame(&InputMsg::Paste(b"rm -rf build\n".to_vec()))]
    );
}

#[test]
fn the_osc_52_pipe_source_replays_the_last_clipboard_write_a_program_made() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    let live = harness.app.conn_gen;

    harness
        .app
        .start_pipe(PipeRegionSource::Osc52, PipeTarget::Paste, false);
    assert!(harness.sent().is_empty(), "no write yet, nothing to pipe");

    harness.app.on_app_event(clipboard_frame(
        ClipboardSelection::CLIPBOARD,
        b"yanked",
        live,
    ));
    harness.app.on_app_event(clipboard_frame(
        ClipboardSelection::PRIMARY,
        b"primary only",
        live,
    ));
    harness
        .app
        .start_pipe(PipeRegionSource::Osc52, PipeTarget::Paste, false);
    assert_eq!(
        harness.sent(),
        vec![input_frame(&InputMsg::Paste(b"yanked".to_vec()))]
    );
}

/// The window's last `c` write: a later one replaces it, a frame from
/// a superseded connection does not, and a session switch keeps it.
#[cfg(unix)]
#[test]
fn the_osc_52_pipe_value_follows_the_latest_live_write_across_a_switch() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    let write =
        |data: &[u8], conn_gen| clipboard_frame(ClipboardSelection::CLIPBOARD, data, conn_gen);
    let live = harness.app.conn_gen;

    harness.app.on_app_event(write(b"first", live));
    harness.app.on_app_event(write(b"second", live));
    assert_eq!(
        harness.app.last_osc_52_write.as_deref(),
        Some(&b"second"[..])
    );

    harness.app.on_app_event(write(b"stale", live + 1));
    assert_eq!(
        harness.app.last_osc_52_write.as_deref(),
        Some(&b"second"[..])
    );

    let _far = land_switch(&runtime, &mut harness, 0xb);
    assert_eq!(
        harness.app.last_osc_52_write.as_deref(),
        Some(&b"second"[..])
    );
}

/// The `clipboard.osc_52 = "mirror"` gate as a backend sees it:
/// program writes are dropped, user writes land.
#[derive(Default)]
struct MirrorGatedClipboard(InMemoryClipboard);

impl Clipboard for MirrorGatedClipboard {
    fn read(&self) -> Result<Vec<u8>, felis_client_core::clipboard::ClipboardError> {
        self.0.read()
    }
    fn write(&self, _bytes: &[u8]) -> Result<(), felis_client_core::clipboard::ClipboardError> {
        Ok(())
    }
    fn write_user(&self, bytes: &[u8]) -> Result<(), felis_client_core::clipboard::ClipboardError> {
        self.0.write(bytes)
    }
}

#[test]
fn the_osc_52_pipe_chord_promotes_a_gated_program_write_to_the_clipboard() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    let clipboard = Arc::new(MirrorGatedClipboard::default());
    harness.app.clipboard = clipboard.clone();
    let conn_gen = harness.app.conn_gen;

    harness.app.on_app_event(clipboard_frame(
        ClipboardSelection::CLIPBOARD,
        b"yanked",
        conn_gen,
    ));
    assert_eq!(
        clipboard.read().unwrap(),
        b"",
        "the gate kept the program out"
    );

    harness
        .app
        .start_pipe(PipeRegionSource::Osc52, PipeTarget::Clipboard, false);
    assert_eq!(clipboard.read().unwrap(), b"yanked");
}

#[test]
fn committed_ime_text_goes_to_the_open_search_bar_and_otherwise_to_the_program() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    let commit = || WindowInput::Ime(ImeInput::Commit("猫".into()));

    harness.app.enter_search_compose();
    harness.app.on_window_input(commit());
    assert!(harness.sent().is_empty(), "the program sees none of it");
    assert_eq!(harness.app.search.label(), "find: 猫_");

    harness.app.on_window_input(WindowInput::Key(press(
        PressedKey::Named(felis_client_core::NamedKey::Escape),
        None,
        Modifiers::empty(),
    )));
    harness.app.on_window_input(commit());
    assert_eq!(
        harness.sent(),
        vec![input_frame(&InputMsg::KeyBytes("猫".into()))]
    );
}

#[test]
fn committed_ime_text_answers_an_open_confirmation() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    harness.app.ferry_paste(b"rm -rf build\n");
    harness
        .app
        .on_window_input(WindowInput::Ime(ImeInput::Commit("猫".into())));
    assert!(harness.app.pending_confirm.is_none(), "canceled");
    assert!(harness.sent().is_empty(), "neither the paste nor the text");
}

/// The daemon would otherwise walk on for the query nobody waits for.
#[test]
fn reopening_the_search_bar_cancels_the_search_still_running() {
    let runtime = runtime();
    let mut harness = app_on(&runtime, absent_daemon("home"), 0xa);
    harness.app.enter_search_compose();
    harness.app.commit_text("foo");
    harness.app.on_window_input(WindowInput::Key(press(
        PressedKey::Named(felis_client_core::NamedKey::Enter),
        None,
        Modifiers::empty(),
    )));
    assert_eq!(harness.sent().len(), 1, "the query");
    harness.app.enter_search_compose();
    assert_eq!(harness.sent().len(), 1, "its cancel");
}
