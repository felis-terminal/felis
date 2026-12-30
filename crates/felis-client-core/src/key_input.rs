//! What a window sends for a keystroke. The daemon encodes the key; this
//! only keeps the frame one the daemon admits.

use felis_protocol::limits::MAX_KEY_TEXT_BYTES;
use felis_protocol::messages::{InputMsg, Key, KeyEvent, KeyEventKind, NamedKey};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInput {
    pub message: InputMsg,
    /// Whether a scrolled-back viewport returns to the live grid first,
    /// on the same ordered stream: the daemon then composes the live view
    /// before the program's response lands.
    pub snaps_to_live: bool,
}

#[must_use]
pub fn key_input(mut event: KeyEvent, effective_minor: u16) -> KeyInput {
    // A daemon predating the key's name would refuse the frame; to it the
    // key is one with no encoding of its own.
    if event.requires().minor > effective_minor {
        event.key = Key::Other;
    }
    // Composed text past the per-key cap is an IME commit wearing a
    // keystroke's clothes; admission would refuse it, so it takes the path
    // a commit takes.
    if let Some(text) = event.text.take_if(|text| text.len() > MAX_KEY_TEXT_BYTES) {
        return KeyInput {
            message: InputMsg::KeyBytes(text.into_bytes()),
            snaps_to_live: true,
        };
    }
    KeyInput {
        snaps_to_live: snaps_to_live(&event),
        message: InputMsg::Key(event),
    }
}

/// A release, a textless [`Key::Other`] (a dead key), or a modifier,
/// lock, media or volume key would otherwise yank the view away
/// mid-selection: Cmd alone snaps before Cmd+C can copy.
fn snaps_to_live(event: &KeyEvent) -> bool {
    event.kind != KeyEventKind::Release
        && match &event.key {
            Key::Other => event.text.is_some(),
            Key::Named(named) => !is_bystander(*named),
            Key::Character(_) => true,
        }
}

const fn is_bystander(named: NamedKey) -> bool {
    matches!(
        named,
        NamedKey::Shift
            | NamedKey::Control
            | NamedKey::Alt
            | NamedKey::Super
            | NamedKey::Hyper
            | NamedKey::Meta
            | NamedKey::IsoLevel3Shift
            | NamedKey::IsoLevel5Shift
            | NamedKey::CapsLock
            | NamedKey::NumLock
            | NamedKey::ScrollLock
            | NamedKey::MediaPlay
            | NamedKey::MediaPause
            | NamedKey::MediaPlayPause
            | NamedKey::MediaStop
            | NamedKey::MediaFastForward
            | NamedKey::MediaRewind
            | NamedKey::MediaTrackNext
            | NamedKey::MediaTrackPrevious
            | NamedKey::MediaRecord
            | NamedKey::VolumeDown
            | NamedKey::VolumeUp
            | NamedKey::VolumeMute
    )
}

#[cfg(test)]
mod tests {
    use felis_protocol::messages::{KeyLocation, KeyMods};

    use super::*;

    const NEWEST: u16 = u16::MAX;

    fn event(key: Key, text: Option<&str>, kind: KeyEventKind) -> KeyEvent {
        KeyEvent {
            key,
            text: text.map(str::to_owned),
            mods: KeyMods::empty(),
            kind,
            location: KeyLocation::Standard,
            unshifted: None,
            base_layout: None,
        }
    }

    fn a(kind: KeyEventKind) -> KeyEvent {
        event(Key::Character("a".to_owned()), Some("a"), kind)
    }

    fn snaps(event: KeyEvent) -> bool {
        key_input(event, NEWEST).snaps_to_live
    }

    #[test]
    fn a_pressed_or_repeated_key_snaps_to_live_and_its_release_does_not() {
        assert!(snaps(a(KeyEventKind::Press)));
        assert!(snaps(a(KeyEventKind::Repeat)));
        assert!(!snaps(a(KeyEventKind::Release)));
        let enter = Key::Named(NamedKey::Enter);
        assert!(snaps(event(enter, None, KeyEventKind::Press)));
    }

    #[test]
    fn a_modifier_lock_media_or_volume_key_does_not_snap_to_live() {
        for named in [
            NamedKey::Shift,
            NamedKey::Super,
            NamedKey::IsoLevel3Shift,
            NamedKey::CapsLock,
            NamedKey::NumLock,
            NamedKey::VolumeUp,
            NamedKey::MediaPlayPause,
        ] {
            assert!(
                !snaps(event(Key::Named(named), None, KeyEventKind::Press)),
                "{named:?}"
            );
        }
    }

    #[test]
    fn a_dead_key_snaps_to_live_only_once_it_composes_text() {
        assert!(!snaps(event(Key::Other, None, KeyEventKind::Press)));
        assert!(snaps(event(Key::Other, Some("é"), KeyEventKind::Press)));
    }

    #[test]
    fn a_key_the_daemon_has_no_name_for_is_sent_as_one_without_a_name() {
        let newer = event(Key::Named(NamedKey::MediaPlay), None, KeyEventKind::Press);
        let minor = newer.requires().minor;
        assert!(minor > 0, "the case needs a key added after minor 0");
        assert_eq!(
            key_input(newer.clone(), minor).message,
            InputMsg::Key(newer.clone())
        );
        assert_eq!(
            key_input(newer.clone(), minor - 1).message,
            InputMsg::Key(KeyEvent {
                key: Key::Other,
                ..newer
            })
        );
    }

    #[test]
    fn text_past_the_per_key_cap_is_sent_as_a_commit() {
        let at_cap = "a".repeat(MAX_KEY_TEXT_BYTES);
        let kept = event(Key::Other, Some(&at_cap), KeyEventKind::Press);
        assert_eq!(key_input(kept.clone(), NEWEST).message, InputMsg::Key(kept));
        let over = at_cap + "a";
        assert_eq!(
            key_input(event(Key::Other, Some(&over), KeyEventKind::Press), NEWEST),
            KeyInput {
                message: InputMsg::KeyBytes(over.into_bytes()),
                snaps_to_live: true,
            }
        );
    }
}
