//! Property: whatever opens, closes, takes the focus or replaces the
//! session while keys are held, a program hears a key repeat or go up
//! exactly when it was told the key is down.

use felis_client_core::protocol::{KeyEventKind, KeyLocation};
use felis_client_core::{Action, Chord, IpcAction, NamedKey};
use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use winit::keyboard::{KeyCode, PhysicalKey};

use super::*;

const KEYS: [KeyCode; 5] = [
    KeyCode::KeyX,
    KeyCode::KeyF,
    KeyCode::KeyY,
    KeyCode::Escape,
    KeyCode::ShiftLeft,
];
/// A line break makes the window ask first.
const PASTE: &[u8] = b"ls\n";
type PerKey<T> = [T; KEYS.len()];

/// `chord` holds Ctrl+Shift, which makes F open the search: the one
/// binding of the test's keymap.
fn event(key: usize, kind: KeyEventKind, chord: bool) -> KeyPress {
    let letter = |c: char| {
        let c = if chord { c.to_ascii_uppercase() } else { c };
        PressedKey::Character(c.to_string())
    };
    let pressed = match KEYS[key] {
        KeyCode::KeyX => letter('x'),
        KeyCode::KeyF => letter('f'),
        KeyCode::KeyY => letter('y'),
        KeyCode::Escape => PressedKey::Named(NamedKey::Escape),
        _ => PressedKey::Modifier(NamedKey::Shift),
    };
    KeyPress {
        physical: PhysicalKey::Code(KEYS[key]),
        text: match &pressed {
            PressedKey::Character(c) if kind != KeyEventKind::Release && !chord => Some(c.clone()),
            _ => None,
        },
        key: pressed,
        mods: if chord {
            Modifiers::CONTROL | Modifiers::SHIFT
        } else {
            Modifiers::empty()
        },
        kind,
        synthetic: false,
        location: KeyLocation::Standard,
        unshifted: None,
        base_layout: None,
    }
}

#[derive(Debug, Clone)]
enum Op {
    Key {
        key: usize,
        kind: KeyEventKind,
        chord: bool,
    },
    AskAboutPaste,
    LoseConnection,
    /// Another session, or the same one again.
    Land {
        elsewhere: bool,
    },
    Leave,
    /// The keys down on return: some let go, some pressed, elsewhere.
    /// X11 and Windows announce them.
    Return {
        held: PerKey<bool>,
        announced: bool,
    },
}

/// The keyboard and the focus, which decide what winit can report next.
#[derive(Debug, Clone)]
struct Keyboard {
    held: PerKey<bool>,
    focused: bool,
}

impl ReferenceStateMachine for Keyboard {
    type State = Self;
    type Transition = Op;

    fn init_state() -> BoxedStrategy<Self> {
        Just(Self {
            held: [false; KEYS.len()],
            focused: true,
        })
        .boxed()
    }

    fn transitions(state: &Self) -> BoxedStrategy<Op> {
        if !state.focused {
            return any::<(PerKey<bool>, bool)>()
                .prop_map(|(held, announced)| Op::Return { held, announced })
                .boxed();
        }
        let held = state.held;
        let key = (0..KEYS.len(), any::<bool>(), 0..5_u8).prop_map(move |(key, chord, next)| {
            Op::Key {
                key,
                kind: match (held[key], next) {
                    // X11 can report a repeat as another press.
                    (false, _) | (true, 0) => KeyEventKind::Press,
                    (true, 1 | 2) => KeyEventKind::Repeat,
                    (true, _) => KeyEventKind::Release,
                },
                chord,
            }
        });
        prop_oneof![
            16 => key,
            2 => Just(Op::AskAboutPaste),
            2 => Just(Op::Leave),
            1 => Just(Op::LoseConnection),
            2 => any::<bool>().prop_map(|elsewhere| Op::Land { elsewhere }),
        ]
        .boxed()
    }

    fn preconditions(state: &Self, op: &Op) -> bool {
        match op {
            Op::Key { key, kind, .. } => {
                state.focused && (state.held[*key] || *kind == KeyEventKind::Press)
            }
            Op::AskAboutPaste | Op::LoseConnection | Op::Land { .. } | Op::Leave => state.focused,
            Op::Return { .. } => !state.focused,
        }
    }

    fn apply(mut state: Self, op: &Op) -> Self {
        match op {
            Op::Key { key, kind, .. } => state.held[*key] = *kind != KeyEventKind::Release,
            Op::AskAboutPaste | Op::LoseConnection | Op::Land { .. } => {}
            Op::Leave => state.focused = false,
            Op::Return { held, .. } => {
                state.focused = true;
                state.held = *held;
            }
        }
        state
    }
}

struct WindowUnderTest {
    harness: AppHarness,
    connected: bool,
    /// The program was told the key went down, and not yet that it is up.
    down: PerKey<bool>,
    runtime: tokio::runtime::Runtime,
}

impl WindowUnderTest {
    fn land(&mut self, elsewhere: bool) {
        let from = self.harness.app.current_session_id;
        let to = if elsewhere { from ^ 1 } else { from };
        let minor = felis_protocol::preface::PROTOCOL_MINOR;
        drop(land_switch_at(&self.runtime, &mut self.harness, to, minor));
        let (outbox, writer) = harness_link();
        self.harness.app.outgoing = Some(outbox);
        self.harness.outgoing = writer;
        self.connected = true;
        if elsewhere {
            self.down = [false; KEYS.len()];
        }
    }

    /// Whether the window has its own use for the key going down.
    fn window_wants(&self, key: usize, chord: bool) -> bool {
        let app = &self.harness.app;
        app.pending_confirm.is_some()
            || match KEYS[key] {
                KeyCode::KeyF if chord => true,
                KeyCode::ShiftLeft => false,
                KeyCode::Escape => app.search.is_open(),
                _ => app.search.is_open() && !chord,
            }
    }

    fn key(&mut self, key: usize, kind: KeyEventKind, chord: bool) {
        let wanted = self.window_wants(key, chord);
        let event = event(key, kind, chord);
        let due = match kind {
            KeyEventKind::Press => !wanted,
            KeyEventKind::Repeat => !wanted && self.down[key],
            KeyEventKind::Release => self.down[key],
        };
        let agreed =
            self.harness.app.pending_confirm.is_some() && event.text.as_deref() == Some("y");
        let expected = if due {
            Some(InputMsg::Key(event.to_wire()))
        } else {
            agreed.then(|| InputMsg::Paste(PASTE.to_vec()))
        };
        let expected: Vec<_> = expected
            .filter(|_| self.connected)
            .iter()
            .map(input_frame)
            .collect();

        self.harness.app.on_window_input(WindowInput::Key(event));
        assert_eq!(self.harness.sent(), expected);

        match kind {
            KeyEventKind::Press => self.down[key] |= due && self.connected,
            KeyEventKind::Repeat => {}
            KeyEventKind::Release => self.down[key] = false,
        }
    }
}

impl StateMachineTest for WindowUnderTest {
    type SystemUnderTest = Self;
    type Reference = Keyboard;

    fn init_test(_: &Keyboard) -> Self {
        let runtime = runtime();
        let mut harness = app_on(&runtime, absent_daemon("keys"), 0xa);
        harness.app.effective_minor = felis_protocol::preface::PROTOCOL_MINOR;
        harness.app.keymap = Keymap::new();
        harness.app.keymap.insert(
            Chord::with_mods(
                Modifiers::CONTROL | Modifiers::SHIFT,
                felis_client_core::KeyCode::Character("f".into()),
            ),
            Action::Ipc(IpcAction::OpenScrollbackSearch),
        );
        Self {
            harness,
            connected: true,
            down: [false; KEYS.len()],
            runtime,
        }
    }

    fn apply(mut sut: Self, _: &Keyboard, op: Op) -> Self {
        match op {
            Op::Key { key, kind, chord } => sut.key(key, kind, chord),
            Op::AskAboutPaste => sut.harness.app.ferry_paste(PASTE),
            Op::LoseConnection => {
                sut.connected = false;
                sut.harness.outgoing = harness_link().1;
            }
            Op::Land { elsewhere } => sut.land(elsewhere),
            Op::Leave => sut.harness.app.on_window_input(WindowInput::Focused(false)),
            Op::Return { held, announced } => {
                sut.harness.app.on_window_input(WindowInput::Focused(true));
                sut.harness.sent();
                for key in (0..KEYS.len()).filter(|&key| announced && held[key]) {
                    let press = KeyPress {
                        synthetic: true,
                        ..event(key, KeyEventKind::Press, false)
                    };
                    sut.harness.app.on_window_input(WindowInput::Key(press));
                }
                assert_eq!(sut.harness.sent(), vec![], "nobody pressed these here");
            }
        }
        sut.harness.sent();
        sut
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn the_program_hears_only_of_keys_it_was_told_are_down(sequential 1..40 => WindowUnderTest);
}
