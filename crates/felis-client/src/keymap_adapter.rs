//! [`PressedKey`] + [`Modifiers`] to `felis_client_core::Chord` adapter.

use felis_client_core::keymap::{Chord, KeyCode, Modifiers};

use crate::window_input::PressedKey;

/// `None` when the key is outside the chord-bindable subset (composite
/// IME strings, dead keys, bare modifiers, unhandled named keys); the
/// input-encoding path keeps owning those.
#[must_use]
pub(crate) fn chord_for(key: &PressedKey, mods: Modifiers) -> Option<Chord> {
    match key {
        PressedKey::Named(named) => Some(Chord::with_mods(mods, KeyCode::Named(*named))),
        PressedKey::Character(text) => Chord::typed(mods, text),
        PressedKey::Modifier(_) | PressedKey::Other => None,
    }
}

#[cfg(test)]
mod tests {
    use winit::keyboard::{Key, ModifiersState, NamedKey};

    use super::*;

    /// End to end from winit, so a future winit version can't rename a
    /// variant unnoticed.
    fn winit_to_chord(key: &Key, mods: ModifiersState) -> Option<Chord> {
        chord_for(
            &crate::input::pressed_key(
                key,
                winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::KeyA),
            ),
            crate::winit_keys::mods(mods),
        )
    }

    #[test]
    fn a_shifted_letter_matches_its_lowercase_binding() {
        let chord = winit_to_chord(
            &Key::Character("V".into()),
            ModifiersState::CONTROL | ModifiersState::SHIFT,
        );
        assert_eq!(chord, Some("ctrl+shift+v".parse().unwrap()));
    }

    #[test]
    fn named_keys_map_one_to_one() {
        // A future winit version can't rename a variant unnoticed.
        let cases: &[(NamedKey, &str)] = &[
            (NamedKey::Enter, "enter"),
            (NamedKey::Tab, "tab"),
            (NamedKey::Escape, "escape"),
            (NamedKey::Space, "space"),
            (NamedKey::Backspace, "backspace"),
            (NamedKey::Insert, "insert"),
            (NamedKey::Delete, "delete"),
            (NamedKey::Home, "home"),
            (NamedKey::End, "end"),
            (NamedKey::PageUp, "page_up"),
            (NamedKey::PageDown, "page_down"),
            (NamedKey::ArrowUp, "up"),
            (NamedKey::ArrowDown, "down"),
            (NamedKey::ArrowLeft, "left"),
            (NamedKey::ArrowRight, "right"),
            (NamedKey::F1, "f1"),
            (NamedKey::F12, "f12"),
        ];
        for (winit_key, expect) in cases {
            let chord = winit_to_chord(&Key::Named(*winit_key), ModifiersState::empty())
                .unwrap_or_else(|| panic!("expected {winit_key:?} to map"));
            assert_eq!(chord.to_string(), *expect, "winit {winit_key:?}");
        }
    }

    #[test]
    fn named_keys_outside_subset_return_none() {
        // Modifier keys are never the key part of a chord; `None` punts to
        // the encoder path, which ignores standalone modifier presses.
        assert!(winit_to_chord(&Key::Named(NamedKey::Shift), ModifiersState::empty()).is_none());
    }
}
