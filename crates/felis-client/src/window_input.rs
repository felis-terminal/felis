//! The window input `App` handles, in felis terms. `winit_keys` and the
//! `window_event` adapter translate winit's into it, so a test can drive
//! `App::on_window_input` without a window.

use std::path::PathBuf;

use felis_client_core::pointer::WheelDelta;
use felis_client_core::protocol::{Key, KeyEvent, KeyEventKind, KeyLocation, MouseButton};
use felis_client_core::{Modifiers, NamedKey};
use winit::dpi::PhysicalPosition;
use winit::keyboard::PhysicalKey;

pub(crate) enum WindowInput {
    Modifiers(Modifiers),
    Focused(bool),
    ColorScheme {
        dark: bool,
    },
    PointerLeft,
    /// Physical window pixels.
    PointerMoved(PhysicalPosition<f64>),
    Button {
        pressed: bool,
        button: MouseButton,
    },
    Wheel(WheelDelta),
    Key(KeyPress),
    Ime(ImeInput),
    DroppedFile(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ImeInput {
    Enabled,
    /// The composition so far and its byte-offset cursor range.
    Preedit(String, Option<(usize, usize)>),
    Commit(String),
    Disabled,
}

/// One key event after Option composition (`option_compose`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyPress {
    /// Pairs a release with its press: `key` can differ between the two
    /// when Shift is let go first.
    pub(crate) physical: PhysicalKey,
    pub(crate) key: PressedKey,
    pub(crate) text: Option<String>,
    pub(crate) mods: Modifiers,
    pub(crate) kind: KeyEventKind,
    /// Not a keystroke: X11 and Windows report the keys already held when
    /// the window gains focus, and let go of them when it loses it.
    pub(crate) synthetic: bool,
    pub(crate) location: KeyLocation,
    pub(crate) unshifted: Option<char>,
    pub(crate) base_layout: Option<char>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PressedKey {
    Named(NamedKey),
    Character(String),
    /// A modifier key or Caps Lock alone, which an open confirmation bar
    /// lets through on the way to `Y`.
    Modifier(NamedKey),
    /// Dead keys, media keys and every named key felis does not bind.
    Other,
}

impl KeyPress {
    /// The bytes it reaches the child as are the daemon's to decide,
    /// against the keyboard modes it owns (docs/explanation/input.md
    /// "Keyboard").
    pub(crate) fn to_wire(&self) -> KeyEvent {
        KeyEvent {
            key: match &self.key {
                PressedKey::Named(named) | PressedKey::Modifier(named) => Key::Named(*named),
                PressedKey::Character(s) => Key::Character(s.clone()),
                PressedKey::Other => Key::Other,
            },
            text: self.text.clone(),
            mods: self.mods,
            kind: self.kind,
            location: self.location,
            unshifted: self.unshifted,
            base_layout: self.base_layout,
        }
    }
}
