//! DTO for [`InputMsg`], the terminal input a browser view sends on
//! its attach stream.

use felis_protocol::messages::{
    Directed as _, FKey, InputMods, InputMsg, Key, KeyEvent, KeyEventKind, KeyLocation, KeyMods,
    MouseAction, MouseButton, MouseEvent, NamedKey, PromptJump,
};

use super::DtoError;
use super::common::{Base64, RequestedDimsJson, ViewportAnchorJson};

/// Lowest function-key index `FKey` admits.
pub const F_KEY_MIN: u8 = 1;

/// Highest function-key index `FKey` admits.
pub const F_KEY_MAX: u8 = 35;

/// Every key modifier this build defines.
pub const KEY_MODS_MAX: u8 = KeyMods::all().bits();

/// Every mouse modifier the xterm encoding has a bit for.
pub const INPUT_MODS_MAX: u8 = InputMods::all().bits();

json_dto! {
    #[serde(rename_all = "snake_case")]
    pub enum PromptJumpJson {
        Previous,
        Next,
    }

    #[serde(rename_all = "snake_case")]
    pub enum MouseButtonJson {
        Left,
        Middle,
        Right,
        WheelUp,
        WheelDown,
        WheelLeft,
        WheelRight,
        Button8,
        Button9,
        Button10,
        Button11,
    }

    #[serde(rename_all = "snake_case")]
    pub enum MouseActionJson {
        Press,
        Release,
        Drag,
        Motion,
    }

    #[serde(rename_all = "snake_case")]
    pub enum KeyEventKindJson {
        Press,
        Repeat,
        Release,
    }

    #[serde(rename_all = "snake_case")]
    pub enum KeyLocationJson {
        Standard,
        Left,
        Right,
        Numpad,
    }

    /// The named keys felis bridges.
    #[serde(tag = "name", rename_all = "snake_case")]
    pub enum NamedKeyJson {
        Enter,
        Tab,
        Escape,
        Space,
        Backspace,
        Insert,
        Delete,
        Home,
        End,
        PageUp,
        PageDown,
        ArrowUp,
        ArrowDown,
        ArrowLeft,
        ArrowRight,
        /// Function-key index, `1..=35`.
        F {
            #[cfg_attr(feature = "schema", schemars(range(min = F_KEY_MIN, max = F_KEY_MAX)))]
            index: u8,
        },
    }

    /// The logical key a keystroke resolved to.
    #[serde(tag = "key", rename_all = "snake_case")]
    pub enum KeyJson {
        Named { named: NamedKeyJson },
        Character { text: String },
        /// A dead key or a bare modifier: no encoding of its own.
        Other,
    }

    #[non_exhaustive]
    pub struct KeyEventJson {
        pub key: KeyJson,
        pub text: Option<String>,
        /// Bits 0–3: ctrl, shift, alt, super
        /// (`felis.proto` `InputKeyEvent.mods`).
        #[cfg_attr(feature = "schema", schemars(range(max = KEY_MODS_MAX)))]
        pub mods: u8,
        pub kind: KeyEventKindJson,
        pub location: KeyLocationJson,
        /// A `character` key's key with no modifier applied
        /// (`felis.proto` `InputKeyEvent.unshifted`); absent when unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub unshifted: Option<char>,
        /// What the physical key types on the PC-101 US layout
        /// (`felis.proto` `InputKeyEvent.base_layout`), which a browser
        /// view can derive from `KeyboardEvent.code`; absent when unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub base_layout: Option<char>,
    }

    #[non_exhaustive]
    pub struct MouseEventJson {
        /// `null` for a bare motion.
        pub button: Option<MouseButtonJson>,
        pub action: MouseActionJson,
        /// Bits 0–2: shift, alt, ctrl. xterm has no Super bit.
        #[cfg_attr(feature = "schema", schemars(range(max = INPUT_MODS_MAX)))]
        pub mods: u8,
        /// Cell column, 1-based.
        pub x: u16,
        /// Cell row, 1-based.
        pub y: u16,
        /// Pixel column in the text area, 1-based.
        pub px: u16,
        /// Pixel row in the text area, 1-based.
        pub py: u16,
    }

    /// Input-family frames.
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum InputJson {
        KeyBytes { bytes: Base64 },
        Paste { bytes: Base64 },
        Mouse { event: MouseEventJson },
        Resize { dims: RequestedDimsJson },
        FocusChange { focused: bool },
        ColorScheme { dark: bool },
        Viewport {
            lines_from_bottom: u32,
            /// The anchor of the browsing `viewport_state` this offset
            /// was computed from; absent reads it against the current
            /// bottom.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            anchor: Option<ViewportAnchorJson>,
        },
        /// Scrolls from wherever the daemon holds the view, so steps
        /// sent before a reply lands accumulate.
        #[cfg_attr(feature = "schema", schemars(extend("x-felis-minor" = 2)))]
        ViewportStep {
            /// Positive toward history, negative toward the live bottom.
            rows: i32,
        },
        JumpPrompt { direction: PromptJumpJson },
        NextGridFrame,
        Key { event: KeyEventJson },
    }
}

impl InputJson {
    /// The minor that defines this input.
    #[must_use]
    pub const fn minor(&self) -> u32 {
        match self {
            Self::ViewportStep { .. } => 2,
            Self::KeyBytes { .. }
            | Self::Paste { .. }
            | Self::Mouse { .. }
            | Self::Resize { .. }
            | Self::FocusChange { .. }
            | Self::ColorScheme { .. }
            | Self::Viewport { .. }
            | Self::JumpPrompt { .. }
            | Self::NextGridFrame
            | Self::Key { .. } => 0,
        }
    }
}

plain_enum!(PromptJumpJson, PromptJump, Previous, Next);
plain_enum!(
    MouseButtonJson,
    MouseButton,
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
    Button8,
    Button9,
    Button10,
    Button11
);
plain_enum!(MouseActionJson, MouseAction, Press, Release, Drag, Motion);
plain_enum!(KeyEventKindJson, KeyEventKind, Press, Repeat, Release);
plain_enum!(KeyLocationJson, KeyLocation, Standard, Left, Right, Numpad);

macro_rules! named_key {
    ($($variant:ident),+ $(,)?) => {
        impl NamedKeyJson {
            /// `None` for a key version 1 does not name.
            const fn from_named(key: NamedKey) -> Option<Self> {
                Some(match key {
                    $(NamedKey::$variant => Self::$variant,)+
                    NamedKey::F(index) => Self::F { index: index.get() },
                    _ => return None,
                })
            }
        }

        impl TryFrom<NamedKeyJson> for NamedKey {
            type Error = DtoError;

            fn try_from(key: NamedKeyJson) -> Result<Self, Self::Error> {
                Ok(match key {
                    $(NamedKeyJson::$variant => Self::$variant,)+
                    NamedKeyJson::F { index } => Self::F(
                        FKey::new(index)
                            .ok_or_else(|| DtoError::field("index", "a function key is 1..=35"))?,
                    ),
                })
            }
        }
    };
}

named_key!(
    Enter, Tab, Escape, Space, Backspace, Insert, Delete, Home, End, PageUp, PageDown, ArrowUp,
    ArrowDown, ArrowLeft, ArrowRight
);

impl From<Key> for KeyJson {
    fn from(key: Key) -> Self {
        match key {
            // What a front-end that cannot name the key sends.
            Key::Named(named) => match NamedKeyJson::from_named(named) {
                Some(named) => Self::Named { named },
                None => Self::Other,
            },
            Key::Character(text) => Self::Character { text },
            Key::Other => Self::Other,
        }
    }
}

impl TryFrom<KeyJson> for Key {
    type Error = DtoError;

    fn try_from(key: KeyJson) -> Result<Self, Self::Error> {
        Ok(match key {
            KeyJson::Named { named } => Self::Named(named.try_into()?),
            KeyJson::Character { text } => Self::Character(text),
            KeyJson::Other => Self::Other,
        })
    }
}

impl From<KeyEvent> for KeyEventJson {
    fn from(event: KeyEvent) -> Self {
        Self {
            key: event.key.into(),
            text: event.text,
            mods: event.mods.bits(),
            kind: event.kind.into(),
            location: event.location.into(),
            unshifted: event.unshifted,
            base_layout: event.base_layout,
        }
    }
}

impl TryFrom<KeyEventJson> for KeyEvent {
    type Error = DtoError;

    fn try_from(event: KeyEventJson) -> Result<Self, Self::Error> {
        Ok(Self {
            key: event.key.try_into()?,
            text: event.text,
            mods: KeyMods::from_bits(event.mods)
                .ok_or_else(|| DtoError::field("mods", "a reserved key modifier bit is set"))?,
            kind: event.kind.into(),
            location: event.location.into(),
            unshifted: event.unshifted,
            base_layout: event.base_layout,
        })
    }
}

impl From<MouseEvent> for MouseEventJson {
    fn from(event: MouseEvent) -> Self {
        Self {
            button: event.button.map(Into::into),
            action: event.action.into(),
            mods: event.mods.bits(),
            x: event.x,
            y: event.y,
            px: event.px,
            py: event.py,
        }
    }
}

impl TryFrom<MouseEventJson> for MouseEvent {
    type Error = DtoError;

    fn try_from(event: MouseEventJson) -> Result<Self, DtoError> {
        Ok(Self {
            button: event.button.map(Into::into),
            action: event.action.into(),
            mods: InputMods::from_bits(event.mods)
                .ok_or_else(|| DtoError::field("mods", "a reserved mouse modifier bit is set"))?,
            x: event.x,
            y: event.y,
            px: event.px,
            py: event.py,
        })
    }
}

impl TryFrom<InputMsg> for InputJson {
    type Error = DtoError;

    fn try_from(msg: InputMsg) -> Result<Self, DtoError> {
        Ok(match msg {
            InputMsg::KeyBytes(bytes) => Self::KeyBytes {
                bytes: bytes.into(),
            },
            InputMsg::Paste(bytes) => Self::Paste {
                bytes: bytes.into(),
            },
            InputMsg::Mouse(event) => Self::Mouse {
                event: event.into(),
            },
            InputMsg::Resize { dims } => Self::Resize { dims: dims.into() },
            InputMsg::FocusChange { focused } => Self::FocusChange { focused },
            InputMsg::ColorScheme { dark } => Self::ColorScheme { dark },
            InputMsg::Viewport {
                lines_from_bottom,
                anchor,
            } => Self::Viewport {
                lines_from_bottom,
                anchor: anchor.map(Into::into),
            },
            InputMsg::ViewportStep { rows } => Self::ViewportStep { rows },
            InputMsg::JumpPrompt { direction } => Self::JumpPrompt {
                direction: direction.into(),
            },
            InputMsg::NextGridFrame => Self::NextGridFrame,
            InputMsg::Key(event) => Self::Key {
                event: event.into(),
            },
            ref outside @ InputMsg::AnnounceOutput { .. } => {
                return Err(DtoError::Outside(outside.variant()));
            }
        })
    }
}

impl TryFrom<InputJson> for InputMsg {
    type Error = DtoError;

    fn try_from(msg: InputJson) -> Result<Self, Self::Error> {
        Ok(match msg {
            InputJson::KeyBytes { bytes } => Self::KeyBytes(bytes.0),
            InputJson::Paste { bytes } => Self::Paste(bytes.0),
            InputJson::Mouse { event } => Self::Mouse(event.try_into()?),
            InputJson::Resize { dims } => Self::Resize { dims: dims.into() },
            InputJson::FocusChange { focused } => Self::FocusChange { focused },
            InputJson::ColorScheme { dark } => Self::ColorScheme { dark },
            InputJson::Viewport {
                lines_from_bottom,
                anchor,
            } => Self::Viewport {
                lines_from_bottom,
                anchor: anchor.map(Into::into),
            },
            InputJson::ViewportStep { rows } => Self::ViewportStep { rows },
            InputJson::JumpPrompt { direction } => Self::JumpPrompt {
                direction: direction.into(),
            },
            InputJson::NextGridFrame => Self::NextGridFrame,
            InputJson::Key { event } => Self::Key(event.try_into()?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewport_step_keeps_its_sign_and_range() {
        for rows in [i32::MIN, -1, 1, i32::MAX] {
            let step = InputMsg::ViewportStep { rows };
            let json = InputJson::try_from(step.clone()).unwrap();
            assert_eq!(InputMsg::try_from(json).unwrap(), step);
        }
    }

    #[test]
    fn an_announce_output_opt_in_is_refused_as_outside_the_format() {
        assert!(matches!(
            InputJson::try_from(InputMsg::AnnounceOutput { enabled: true }),
            Err(DtoError::Outside(_))
        ));
    }

    fn key_event(mods: u8) -> KeyEventJson {
        KeyEventJson {
            key: KeyJson::Other,
            text: None,
            mods,
            kind: KeyEventKindJson::Press,
            location: KeyLocationJson::Standard,
            unshifted: None,
            base_layout: None,
        }
    }

    #[test]
    fn a_key_the_format_does_not_name_is_written_as_other() {
        assert_eq!(KeyJson::from(Key::Named(NamedKey::Menu)), KeyJson::Other);
        assert_eq!(
            KeyJson::from(Key::Named(NamedKey::Enter)),
            KeyJson::Named {
                named: NamedKeyJson::Enter
            }
        );
    }

    #[test]
    fn a_key_event_reads_its_alternate_keys_as_optional() {
        let without: KeyEventJson = serde_json::from_value(serde_json::json!({
            "key": { "key": "character", "text": "#" },
            "text": "#", "mods": 3, "kind": "press", "location": "standard",
        }))
        .unwrap();
        let without = KeyEvent::try_from(without).unwrap();
        assert_eq!((without.unshifted, without.base_layout), (None, None));

        let with = KeyEvent {
            unshifted: Some('3'),
            base_layout: Some('3'),
            ..without
        };
        let json = serde_json::to_value(KeyEventJson::from(with.clone())).unwrap();
        assert_eq!(
            (&json["unshifted"], &json["base_layout"]),
            (&"3".into(), &"3".into())
        );
        let back: KeyEventJson = serde_json::from_value(json).unwrap();
        assert_eq!(KeyEvent::try_from(back).unwrap(), with);
    }

    fn mouse_event(mods: u8) -> MouseEventJson {
        MouseEventJson {
            button: None,
            action: MouseActionJson::Motion,
            mods,
            x: 1,
            y: 1,
            px: 1,
            py: 1,
        }
    }

    /// The published bounds are the constructor's, not a second pair
    /// written for the schema.
    #[test]
    fn the_published_function_key_bounds_are_the_ones_fkey_admits() {
        assert!(FKey::new(F_KEY_MIN).is_some());
        assert!(FKey::new(F_KEY_MAX).is_some());
        assert!(FKey::new(F_KEY_MIN - 1).is_none());
        assert!(FKey::new(F_KEY_MAX + 1).is_none());
    }

    /// A modifier this build does not define must not decode as the
    /// modifiers with that bit dropped, which would replay a different
    /// keystroke.
    #[test]
    fn a_reserved_key_modifier_bit_is_refused() {
        assert!(matches!(
            KeyEvent::try_from(key_event(KEY_MODS_MAX + 1)),
            Err(DtoError::Field { field: "mods", .. })
        ));
    }

    #[test]
    fn every_defined_key_modifier_bit_is_accepted() {
        assert!(KeyEvent::try_from(key_event(KEY_MODS_MAX)).is_ok());
    }

    #[test]
    fn a_reserved_mouse_modifier_bit_is_refused() {
        assert!(matches!(
            MouseEvent::try_from(mouse_event(INPUT_MODS_MAX + 1)),
            Err(DtoError::Field { field: "mods", .. })
        ));
    }

    #[test]
    fn every_defined_mouse_modifier_bit_is_accepted() {
        assert!(MouseEvent::try_from(mouse_event(INPUT_MODS_MAX)).is_ok());
    }
}
