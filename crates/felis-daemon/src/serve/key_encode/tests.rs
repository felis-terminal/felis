use felis_protocol::messages::FKey;

use super::*;

fn lit(s: &str) -> Key {
    Key::Character(s.into())
}

/// Every argument of [`super::encode`], with the event kind as the
/// press flag the legacy encodings are specified in terms of.
#[allow(clippy::fn_params_excessive_bools)]
fn encode(
    key: &Key,
    text: Option<&str>,
    mods: Modifiers,
    is_press: bool,
    kitty_kbd_flags: KittyKbdFlags,
    modify_other_keys: ModifyOtherKeys,
    application_cursor: bool,
    application_keypad: bool,
    win32_input_mode: bool,
    key_location: KeyLocation,
) -> Option<Vec<u8>> {
    super::encode(
        key,
        text,
        mods,
        if is_press {
            KeyEventKind::Press
        } else {
            KeyEventKind::Release
        },
        kitty_kbd_flags,
        modify_other_keys,
        application_cursor,
        application_keypad,
        win32_input_mode,
        key_location,
        Alternates::default(),
    )
}

fn encode_no_app_cursor(
    key: &Key,
    text: Option<&str>,
    mods: Modifiers,
    is_press: bool,
    kitty_kbd_flags: KittyKbdFlags,
) -> Option<Vec<u8>> {
    encode(
        key,
        text,
        mods,
        is_press,
        kitty_kbd_flags,
        /* modify_other_keys = */ ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ false,
        /* win32_input_mode = */ false,
        /* key_location = */ KeyLocation::Standard,
    )
}

fn encode_mok(
    key: &Key,
    text: Option<&str>,
    mods: Modifiers,
    modify_other_keys: ModifyOtherKeys,
) -> Option<Vec<u8>> {
    encode(
        key,
        text,
        mods,
        /* is_press = */ true,
        /* kitty_kbd_flags = */ KittyKbdFlags::empty(),
        modify_other_keys,
        /* application_cursor = */ false,
        /* application_keypad = */ false,
        /* win32_input_mode = */ false,
        /* key_location = */ KeyLocation::Standard,
    )
}

#[test]
fn ascii_letter_passes_text_through() {
    let bytes = encode_no_app_cursor(
        &lit("a"),
        Some("a"),
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(b"a".to_vec()));
}

#[test]
fn ctrl_a_maps_to_soh() {
    let bytes = encode_no_app_cursor(
        &lit("a"),
        Some("a"),
        Modifiers::CONTROL,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(vec![0x01]));
}

#[test]
fn ctrl_uppercase_a_also_maps_to_soh() {
    let bytes = encode_no_app_cursor(
        &lit("A"),
        Some("A"),
        Modifiers::CONTROL,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(vec![0x01]));
}

#[test]
fn ctrl_left_bracket_maps_to_esc() {
    let bytes = encode_no_app_cursor(
        &lit("["),
        Some("["),
        Modifiers::CONTROL,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(vec![0x1b]));
}

#[test]
fn alt_letter_emits_meta_prefixed_lowercase() {
    let bytes = encode_no_app_cursor(
        &lit("b"),
        Some("b"),
        Modifiers::ALT,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(vec![0x1b, b'b']));
}

#[test]
fn alt_uppercase_letter_keeps_its_case_after_meta_prefix() {
    let bytes = encode_no_app_cursor(
        &lit("B"),
        Some("B"),
        Modifiers::ALT | Modifiers::SHIFT,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(vec![0x1b, b'B']));
}

#[test]
fn ctrl_space_and_backspace_emit_xterm_c0() {
    for (key, mods, expected) in [
        (NamedKey::Space, Modifiers::CONTROL, &[0x00][..]),
        (
            NamedKey::Space,
            Modifiers::CONTROL | Modifiers::SHIFT,
            &[0x00][..],
        ),
        (NamedKey::Backspace, Modifiers::CONTROL, &[0x08][..]),
        (
            NamedKey::Backspace,
            Modifiers::CONTROL | Modifiers::SHIFT,
            &[0x08][..],
        ),
        (
            NamedKey::Space,
            Modifiers::CONTROL | Modifiers::ALT,
            &[0x1b, 0x00][..],
        ),
        (
            NamedKey::Backspace,
            Modifiers::CONTROL | Modifiers::ALT,
            &[0x1b, 0x08][..],
        ),
        (
            NamedKey::Space,
            Modifiers::CONTROL | Modifiers::SUPER,
            &b"\x1b[32;13u"[..],
        ),
    ] {
        let bytes =
            encode_no_app_cursor(&Key::Named(key), None, mods, true, KittyKbdFlags::empty());
        assert_eq!(bytes.as_deref(), Some(expected), "{key:?} {mods:?}");
    }
}

#[test]
fn ctrl_digit_and_punctuation_follow_xterm_table() {
    for (s, expected) in [
        ("2", 0x00),
        ("3", 0x1b),
        ("4", 0x1c),
        ("5", 0x1d),
        ("6", 0x1e),
        ("7", 0x1f),
        ("8", 0x7f),
        ("/", 0x1f),
        ("?", 0x7f),
    ] {
        let bytes = encode_no_app_cursor(
            &lit(s),
            Some(s),
            Modifiers::CONTROL,
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(bytes, Some(vec![expected]), "Ctrl+{s}");
        let bytes = encode_no_app_cursor(
            &lit(s),
            Some(s),
            Modifiers::CONTROL | Modifiers::ALT,
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(bytes, Some(vec![0x1b, expected]), "Ctrl+Alt+{s}");
    }
}

#[test]
fn ctrl_digit_outside_xterm_table_passes_text_through() {
    for s in ["1", "9", "0"] {
        let bytes = encode_no_app_cursor(
            &lit(s),
            Some(s),
            Modifiers::CONTROL,
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(bytes, Some(s.as_bytes().to_vec()), "Ctrl+{s}");
    }
}

#[test]
fn modify_other_keys_level1_leaves_fixed_legacy_bytes_to_unescaped_keys() {
    for (key, mods, expected) in [
        (Key::Named(NamedKey::Space), Modifiers::CONTROL, &[0x00][..]),
        (
            Key::Named(NamedKey::Backspace),
            Modifiers::CONTROL,
            &[0x08][..],
        ),
        (
            lit("B"),
            Modifiers::ALT | Modifiers::SHIFT,
            &[0x1b, b'B'][..],
        ),
    ] {
        let bytes = encode_mok(&key, None, mods, ModifyOtherKeys::Level1);
        assert_eq!(bytes.as_deref(), Some(expected), "{key:?} {mods:?}");
    }
}

#[test]
fn kitty_flags_without_csi_u_leave_fixed_legacy_bytes() {
    for (key, mods, expected) in [
        (Key::Named(NamedKey::Space), Modifiers::CONTROL, &[0x00][..]),
        (
            lit("B"),
            Modifiers::ALT | Modifiers::SHIFT,
            &[0x1b, b'B'][..],
        ),
    ] {
        let bytes = encode_no_app_cursor(&key, None, mods, true, KittyKbdFlags::REPORT_EVENT_TYPES);
        assert_eq!(bytes.as_deref(), Some(expected), "{key:?} {mods:?}");
    }
}

#[test]
fn modify_other_keys_level1_still_escapes_ctrl_digit() {
    let bytes = encode_mok(
        &lit("2"),
        Some("2"),
        Modifiers::CONTROL,
        ModifyOtherKeys::Level1,
    );
    assert_eq!(bytes, Some(b"\x1b[50;5u".to_vec()));
}

#[test]
fn alt_period_emits_meta_prefixed_dot() {
    let bytes = encode_no_app_cursor(
        &lit("."),
        Some("."),
        Modifiers::ALT,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(vec![0x1b, b'.']));
}

#[test]
fn ctrl_alt_letter_emits_meta_prefixed_c0() {
    let mods = Modifiers::CONTROL | Modifiers::ALT;
    let bytes = encode_no_app_cursor(&lit("a"), Some("a"), mods, true, KittyKbdFlags::empty());
    assert_eq!(bytes, Some(vec![0x1b, 0x01]));
}

#[test]
fn alt_non_ascii_falls_through_to_text_passthrough() {
    let bytes = encode_no_app_cursor(
        &lit("α"),
        Some("α"),
        Modifiers::ALT,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(
        bytes,
        Some("α".as_bytes().to_vec()),
        "non-ASCII Alt+letter must pass through, no spurious ESC"
    );
}

#[test]
fn alt_named_keys_meta_prefix_their_bare_body() {
    let cases: [(NamedKey, &[u8]); 4] = [
        (NamedKey::Backspace, &[0x1b, 0x7f]),
        (NamedKey::Space, b"\x1b "),
        (NamedKey::Escape, &[0x1b, 0x1b]),
        (NamedKey::Tab, b"\x1b\t"),
    ];
    for (key, expected) in cases {
        let bytes = encode_no_app_cursor(
            &Key::Named(key),
            None,
            Modifiers::ALT,
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(
            bytes.as_deref(),
            Some(expected),
            "{key:?} under Alt must meta-prefix"
        );
    }
}

#[test]
fn legacy_c0_keys_outside_the_c0_table_are_csi_u() {
    let all_three = Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT;
    for (named, mods, expected) in [
        (NamedKey::Enter, Modifiers::SUPER, "\x1b[13;9u"),
        (NamedKey::Escape, Modifiers::SUPER, "\x1b[27;9u"),
        (
            NamedKey::Space,
            Modifiers::ALT | Modifiers::SUPER,
            "\x1b[32;11u",
        ),
        (
            NamedKey::Tab,
            Modifiers::SHIFT | Modifiers::SUPER,
            "\x1b[9;10u",
        ),
        (NamedKey::Backspace, all_three, "\x1b[127;8u"),
    ] {
        let bytes =
            encode_no_app_cursor(&Key::Named(named), None, mods, true, KittyKbdFlags::empty());
        assert_eq!(
            bytes,
            Some(expected.as_bytes().to_vec()),
            "{mods:?}+{named:?}"
        );
    }
}

#[test]
fn alternate_keys_ride_on_a_legacy_csi_u_press() {
    let flags = KittyKbdFlags::REPORT_EVENT_TYPES | KittyKbdFlags::REPORT_ALTERNATE_KEYS;
    let bytes = kitty(
        &lit("A"),
        Some("A"),
        Modifiers::CONTROL | Modifiers::SHIFT,
        KeyEventKind::Press,
        flags,
        false,
    );
    assert_eq!(bytes, Some(b"\x1b[97:65;6u".to_vec()));
}

#[test]
fn legacy_super_with_a_non_ascii_key_is_csi_u() {
    for text in [Some("с"), None] {
        let bytes = encode_no_app_cursor(
            &lit("с"),
            text,
            Modifiers::SUPER,
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(bytes, Some(b"\x1b[1089;9u".to_vec()), "text {text:?}");
    }
}

#[test]
fn event_types_alone_report_releases_of_legacy_csi_u_keys_only() {
    let flags = KittyKbdFlags::REPORT_EVENT_TYPES;
    let release = |key: &Key, mods| kitty(key, None, mods, KeyEventKind::Release, flags, false);
    assert_eq!(
        release(&lit("A"), Modifiers::CONTROL | Modifiers::SHIFT),
        Some(b"\x1b[97;6:3u".to_vec())
    );
    assert_eq!(
        release(&lit("a"), Modifiers::SUPER),
        Some(b"\x1b[97;9:3u".to_vec())
    );
    assert_eq!(release(&lit("a"), Modifiers::CONTROL), None);
    assert_eq!(
        release(&Key::Named(NamedKey::Escape), Modifiers::empty()),
        None
    );
}

#[test]
fn unmodified_named_keys_keep_their_bare_byte() {
    for (key, expected) in [
        (NamedKey::Enter, &b"\r"[..]),
        (NamedKey::Backspace, &[0x7f][..]),
        (NamedKey::Tab, &b"\t"[..]),
        (NamedKey::Escape, &[0x1b][..]),
        (NamedKey::Space, &b" "[..]),
    ] {
        let bytes = encode_no_app_cursor(
            &Key::Named(key),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(bytes.as_deref(), Some(expected), "{key:?} bare form");
    }
}

#[test]
fn legacy_alt_with_super_is_csi_u() {
    let mods = Modifiers::ALT | Modifiers::SUPER;
    let bytes = encode_no_app_cursor(&lit("a"), Some("a"), mods, true, KittyKbdFlags::empty());
    assert_eq!(bytes, Some(b"\x1b[97;11u".to_vec()));
}

#[test]
fn enter_yields_carriage_return() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(b"\r".to_vec()));
}

#[test]
fn alt_enter_prepends_escape() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::ALT,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(b"\x1b\r".to_vec()));
}

#[test]
fn backspace_yields_del() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Backspace),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(vec![0x7f]));
}

#[test]
fn unmodified_cursor_and_editing_keys_keep_bare_legacy_form() {
    for (key, expected) in [
        (NamedKey::ArrowUp, &b"\x1b[A"[..]),
        (NamedKey::ArrowDown, &b"\x1b[B"[..]),
        (NamedKey::ArrowRight, &b"\x1b[C"[..]),
        (NamedKey::ArrowLeft, &b"\x1b[D"[..]),
        (NamedKey::Home, &b"\x1b[H"[..]),
        (NamedKey::End, &b"\x1b[F"[..]),
        (NamedKey::PageUp, &b"\x1b[5~"[..]),
        (NamedKey::Delete, &b"\x1b[3~"[..]),
    ] {
        let bytes = encode_no_app_cursor(
            &Key::Named(key),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(bytes.as_deref(), Some(expected), "{key:?}");
    }
}

#[test]
fn f1_through_f4_emit_ss3_bare_form() {
    let cases: [(NamedKey, &[u8]); 4] = [
        (NamedKey::F(FKey::lit(1)), b"\x1bOP"),
        (NamedKey::F(FKey::lit(2)), b"\x1bOQ"),
        (NamedKey::F(FKey::lit(3)), b"\x1bOR"),
        (NamedKey::F(FKey::lit(4)), b"\x1bOS"),
    ];
    for (key, expected) in cases {
        let bytes = encode_no_app_cursor(
            &Key::Named(key),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(bytes.as_deref(), Some(expected), "{key:?}");
    }
}

#[test]
fn f5_through_f12_emit_csi_tilde_with_xterm_numbers() {
    let cases: [(NamedKey, &[u8]); 8] = [
        (NamedKey::F(FKey::lit(5)), b"\x1b[15~"),
        (NamedKey::F(FKey::lit(6)), b"\x1b[17~"),
        (NamedKey::F(FKey::lit(7)), b"\x1b[18~"),
        (NamedKey::F(FKey::lit(8)), b"\x1b[19~"),
        (NamedKey::F(FKey::lit(9)), b"\x1b[20~"),
        (NamedKey::F(FKey::lit(10)), b"\x1b[21~"),
        (NamedKey::F(FKey::lit(11)), b"\x1b[23~"),
        (NamedKey::F(FKey::lit(12)), b"\x1b[24~"),
    ];
    for (key, expected) in cases {
        let bytes = encode_no_app_cursor(
            &Key::Named(key),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(bytes.as_deref(), Some(expected), "{key:?}");
    }
}

#[test]
fn decckm_swaps_bare_arrows_to_ss3_form() {
    let cases: [(NamedKey, &[u8]); 4] = [
        (NamedKey::ArrowUp, b"\x1bOA"),
        (NamedKey::ArrowDown, b"\x1bOB"),
        (NamedKey::ArrowRight, b"\x1bOC"),
        (NamedKey::ArrowLeft, b"\x1bOD"),
    ];
    for (key, expected) in cases {
        let bytes = encode(
            &Key::Named(key),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
            /* modify_other_keys = */ ModifyOtherKeys::Off,
            /* application_cursor = */ true,
            /* application_keypad = */ false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        );
        assert_eq!(bytes.as_deref(), Some(expected), "{key:?}");
    }
}

#[test]
fn decckm_swaps_bare_home_end_to_ss3_form() {
    assert_eq!(
        encode(
            &Key::Named(NamedKey::Home),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
            ModifyOtherKeys::Off,
            true,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        )
        .as_deref(),
        Some(&b"\x1bOH"[..])
    );
    assert_eq!(
        encode(
            &Key::Named(NamedKey::End),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
            ModifyOtherKeys::Off,
            true,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        )
        .as_deref(),
        Some(&b"\x1bOF"[..])
    );
}

#[test]
fn decckm_does_not_affect_tilde_or_function_keys() {
    let pgup = encode(
        &Key::Named(NamedKey::PageUp),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
        ModifyOtherKeys::Off,
        true,
        false,
        /* win32_input_mode = */ false,
        KeyLocation::Standard,
    );
    assert_eq!(
        pgup.as_deref(),
        Some(&b"\x1b[5~"[..]),
        "tilde-final key unchanged by DECCKM"
    );
    let f1 = encode(
        &Key::Named(NamedKey::F(FKey::lit(1))),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
        ModifyOtherKeys::Off,
        true,
        false,
        /* win32_input_mode = */ false,
        KeyLocation::Standard,
    );
    assert_eq!(
        f1.as_deref(),
        Some(&b"\x1bOP"[..]),
        "F1 stays on its native SS3 form regardless of DECCKM"
    );
}

#[test]
fn application_keypad_numpad_digits_emit_ss3() {
    let digits: [(&str, &[u8]); 11] = [
        ("0", b"\x1bOp"),
        ("1", b"\x1bOq"),
        ("2", b"\x1bOr"),
        ("3", b"\x1bOs"),
        ("4", b"\x1bOt"),
        ("5", b"\x1bOu"),
        ("6", b"\x1bOv"),
        ("7", b"\x1bOw"),
        ("8", b"\x1bOx"),
        ("9", b"\x1bOy"),
        (".", b"\x1bOn"),
    ];
    for (ch, expected) in digits {
        let out = encode(
            &Key::Character(ch.into()),
            Some(ch),
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
            ModifyOtherKeys::Off,
            /* application_cursor = */ false,
            /* application_keypad = */ true,
            /* win32_input_mode = */ false,
            KeyLocation::Numpad,
        );
        assert_eq!(out.as_deref(), Some(expected), "numpad {ch} under DECKPAM");
    }
    let enter = encode(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
        ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ true,
        /* win32_input_mode = */ false,
        KeyLocation::Numpad,
    );
    assert_eq!(
        enter.as_deref(),
        Some(&b"\x1bOM"[..]),
        "numpad Enter under DECKPAM"
    );
}

#[test]
fn application_keypad_off_numpad_digit_passes_through() {
    let digit = encode(
        &Key::Character("0".into()),
        Some("0"),
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
        ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ false,
        /* win32_input_mode = */ false,
        KeyLocation::Numpad,
    );
    assert_eq!(digit.as_deref(), Some(&b"0"[..]));
    let enter = encode(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
        ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ false,
        /* win32_input_mode = */ false,
        KeyLocation::Numpad,
    );
    assert_eq!(enter.as_deref(), Some(&b"\r"[..]));
}

#[test]
fn application_keypad_ignored_without_numpad_location() {
    let out = encode(
        &Key::Character("1".into()),
        Some("1"),
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
        ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ true,
        /* win32_input_mode = */ false,
        KeyLocation::Standard,
    );
    assert_eq!(out.as_deref(), Some(&b"1"[..]));
}

#[test]
fn kitty_flags_supersede_application_keypad() {
    let out = encode(
        &Key::Character("1".into()),
        Some("1"),
        Modifiers::empty(),
        true,
        KittyKbdFlags::DISAMBIGUATE,
        ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ true,
        /* win32_input_mode = */ false,
        KeyLocation::Numpad,
    );
    assert_eq!(out.as_deref(), Some(&b"1"[..]));
}

#[test]
fn mod_bits_truth_table() {
    assert_eq!(mod_bits(Modifiers::empty()), 0);
    assert_eq!(mod_bits(Modifiers::SHIFT), 1);
    assert_eq!(mod_bits(Modifiers::ALT), 2);
    assert_eq!(mod_bits(Modifiers::SHIFT | Modifiers::ALT), 3);
    assert_eq!(mod_bits(Modifiers::CONTROL), 4);
    assert_eq!(mod_bits(Modifiers::CONTROL | Modifiers::SHIFT), 5);
    assert_eq!(mod_bits(Modifiers::CONTROL | Modifiers::ALT), 6);
    assert_eq!(
        mod_bits(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT),
        7
    );
    assert_eq!(mod_bits(Modifiers::SUPER), 8);
}

#[test]
fn shift_tab_emits_csi_z() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Tab),
        None,
        Modifiers::SHIFT,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(b"\x1b[Z".to_vec()));
}

#[test]
fn modifier_only_press_returns_none() {
    let bytes = encode_no_app_cursor(
        &Key::Other,
        None,
        Modifiers::SHIFT,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, None);
}

#[test]
fn esc_legacy_when_disambiguate_flag_is_off() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(vec![0x1b]));
}

#[test]
fn esc_kitty_csi_27_u_when_disambiguate_flag_is_on() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[27u".to_vec()));
}

#[test]
fn esc_kitty_with_alt_modifier_appends_modifier_param() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::ALT,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[27;3u".to_vec()));
}

#[test]
fn esc_kitty_modifier_code_composes_shift_alt_ctrl() {
    let mods = Modifiers::SHIFT | Modifiers::ALT | Modifiers::CONTROL;
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        None,
        mods,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[27;8u".to_vec()));
}

#[test]
fn ctrl_letter_under_bit0_uses_csi_u_with_lowercase_codepoint() {
    let bytes = encode_no_app_cursor(
        &lit("I"),
        Some("I"),
        Modifiers::CONTROL,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[105;5u".to_vec()));
    let bytes = encode_no_app_cursor(
        &lit("i"),
        Some("i"),
        Modifiers::CONTROL,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[105;5u".to_vec()));
}

#[test]
fn alt_letter_under_bit0_uses_csi_u_instead_of_esc_prefix() {
    let bytes = encode_no_app_cursor(
        &lit("a"),
        Some("a"),
        Modifiers::ALT,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[97;3u".to_vec()));
}

#[test]
fn ctrl_alt_letter_under_bit0_combines_modifier_bits() {
    let mods = Modifiers::CONTROL | Modifiers::ALT;
    let bytes = encode_no_app_cursor(
        &lit("a"),
        Some("a"),
        mods,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[97;7u".to_vec()));
}

#[test]
fn shift_only_letter_under_bit0_keeps_text_path() {
    let bytes = encode_no_app_cursor(
        &lit("A"),
        Some("A"),
        Modifiers::SHIFT,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"A".to_vec()));
}

#[test]
fn unmodified_tab_enter_backspace_under_bit0_keep_legacy_bytes() {
    let cases: [(NamedKey, &[u8]); 3] = [
        (NamedKey::Tab, b"\t"),
        (NamedKey::Enter, b"\r"),
        (NamedKey::Backspace, &[0x7f]),
    ];
    for (k, expected) in cases {
        let bytes = encode_no_app_cursor(
            &Key::Named(k),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::DISAMBIGUATE,
        );
        assert_eq!(bytes.as_deref(), Some(expected), "{k:?}");
    }
}

#[test]
fn modified_tab_enter_backspace_under_bit0_use_csi_u() {
    let cases: [(NamedKey, &[u8]); 3] = [
        (NamedKey::Tab, b"\x1b[9;5u"),
        (NamedKey::Enter, b"\x1b[13;5u"),
        (NamedKey::Backspace, b"\x1b[127;5u"),
    ];
    for (k, expected) in cases {
        let bytes = encode_no_app_cursor(
            &Key::Named(k),
            None,
            Modifiers::CONTROL,
            true,
            KittyKbdFlags::DISAMBIGUATE,
        );
        assert_eq!(bytes.as_deref(), Some(expected), "{k:?}");
    }
}

#[test]
fn shift_enter_under_bit0_emits_csi_13_2_u() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::SHIFT,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[13;2u".to_vec()));
}

#[test]
fn shift_backspace_under_bit0_emits_csi_127_2_u() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Backspace),
        None,
        Modifiers::SHIFT,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[127;2u".to_vec()));
}

#[test]
fn shift_tab_under_bit0_keeps_csi_z_legacy_form() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Tab),
        None,
        Modifiers::SHIFT,
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[Z".to_vec()));
}

#[test]
fn shift_tab_under_bit3_does_route_through_csi_u() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Tab),
        None,
        Modifiers::SHIFT,
        true,
        KittyKbdFlags::REPORT_ALL_AS_ESCAPES,
    );
    assert_eq!(bytes, Some(b"\x1b[9;2u".to_vec()));
}

#[test]
fn release_drops_when_event_types_flag_is_off() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::empty(),
        false,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, None);
}

#[test]
fn release_drops_when_disambiguate_is_off_even_with_event_types() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::empty(),
        false,
        KittyKbdFlags::REPORT_EVENT_TYPES,
    );
    assert_eq!(bytes, None);
}

#[test]
fn esc_release_under_bits_0_and_1_emits_csi_with_event_subparam() {
    let flags = KittyKbdFlags::DISAMBIGUATE | KittyKbdFlags::REPORT_EVENT_TYPES;
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::empty(),
        false,
        flags,
    );
    assert_eq!(bytes, Some(b"\x1b[27;1:3u".to_vec()));
}

#[test]
fn esc_release_with_modifier_carries_mod_and_event() {
    let flags = KittyKbdFlags::DISAMBIGUATE | KittyKbdFlags::REPORT_EVENT_TYPES;
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::ALT,
        false,
        flags,
    );
    assert_eq!(bytes, Some(b"\x1b[27;3:3u".to_vec()));
}

#[test]
fn ctrl_letter_release_uses_csi_u_with_event_subparam() {
    let flags = KittyKbdFlags::DISAMBIGUATE | KittyKbdFlags::REPORT_EVENT_TYPES;
    let bytes = encode_no_app_cursor(&lit("i"), Some("i"), Modifiers::CONTROL, false, flags);
    assert_eq!(bytes, Some(b"\x1b[105;5:3u".to_vec()));
}

#[test]
fn release_of_text_path_key_is_dropped() {
    let flags = KittyKbdFlags::DISAMBIGUATE | KittyKbdFlags::REPORT_EVENT_TYPES;
    let bytes = encode_no_app_cursor(&lit("a"), Some("a"), Modifiers::empty(), false, flags);
    assert_eq!(bytes, None);
}

#[test]
fn esc_press_with_associated_text_off_omits_codepoints() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        Some("\x1b"),
        Modifiers::empty(),
        true,
        KittyKbdFlags::DISAMBIGUATE,
    );
    assert_eq!(bytes, Some(b"\x1b[27u".to_vec()));
}

#[test]
fn esc_press_with_associated_text_forces_mod_field() {
    let flags = KittyKbdFlags::DISAMBIGUATE | KittyKbdFlags::REPORT_ASSOCIATED_TEXT;
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        Some("X"),
        Modifiers::empty(),
        true,
        flags,
    );
    assert_eq!(bytes, Some(b"\x1b[27;1;88u".to_vec()));
}

#[test]
fn associated_text_release_does_not_emit_text() {
    let flags = KittyKbdFlags::DISAMBIGUATE
        | KittyKbdFlags::REPORT_EVENT_TYPES
        | KittyKbdFlags::REPORT_ASSOCIATED_TEXT;
    let bytes = encode_no_app_cursor(&lit("i"), Some("i"), Modifiers::CONTROL, false, flags);
    assert_eq!(bytes, Some(b"\x1b[105;5:3u".to_vec()));
}

#[test]
fn bit3_routes_unmodified_letter_through_csi_u() {
    let bytes = encode_no_app_cursor(
        &lit("a"),
        Some("a"),
        Modifiers::empty(),
        true,
        KittyKbdFlags::REPORT_ALL_AS_ESCAPES,
    );
    assert_eq!(bytes, Some(b"\x1b[97u".to_vec()));
}

#[test]
fn bit3_implies_bit0_so_unmodified_esc_csi_u() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::REPORT_ALL_AS_ESCAPES,
    );
    assert_eq!(bytes, Some(b"\x1b[27u".to_vec()));
}

#[test]
fn bit3_unmodified_enter_tab_backspace_use_csi_u() {
    let cases: [(NamedKey, &[u8]); 3] = [
        (NamedKey::Tab, b"\x1b[9u"),
        (NamedKey::Enter, b"\x1b[13u"),
        (NamedKey::Backspace, b"\x1b[127u"),
    ];
    for (k, expected) in cases {
        let bytes = encode_no_app_cursor(
            &Key::Named(k),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::REPORT_ALL_AS_ESCAPES,
        );
        assert_eq!(bytes.as_deref(), Some(expected), "{k:?}");
    }
}

#[test]
fn bit3_with_shift_letter_keeps_lowercase_keycode_with_shift_mod() {
    let bytes = encode_no_app_cursor(
        &lit("A"),
        Some("A"),
        Modifiers::SHIFT,
        true,
        KittyKbdFlags::REPORT_ALL_AS_ESCAPES,
    );
    assert_eq!(bytes, Some(b"\x1b[97;2u".to_vec()));
}

#[test]
fn bit3_with_associated_text_appends_codepoints() {
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES | KittyKbdFlags::REPORT_ASSOCIATED_TEXT;
    let bytes = encode_no_app_cursor(&lit("a"), Some("a"), Modifiers::empty(), true, flags);
    assert_eq!(bytes, Some(b"\x1b[97;1;97u".to_vec()));
}

#[test]
fn associated_text_is_omitted_when_ctrl_makes_the_key_a_control_byte() {
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES | KittyKbdFlags::REPORT_ASSOCIATED_TEXT;
    for (key, keycode) in [
        ("a", "97"),
        ("[", "91"),
        ("2", "50"),
        ("/", "47"),
        (" ", "32"),
    ] {
        let bytes = encode_no_app_cursor(&lit(key), Some(key), Modifiers::CONTROL, true, flags);
        assert_eq!(
            bytes,
            Some(format!("\x1b[{keycode};5u").into_bytes()),
            "Ctrl+{key}"
        );
    }
}

#[test]
fn associated_text_is_kept_for_a_ctrl_key_with_no_control_byte() {
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES | KittyKbdFlags::REPORT_ASSOCIATED_TEXT;
    let bytes = encode_no_app_cursor(&lit("1"), Some("1"), Modifiers::CONTROL, true, flags);
    assert_eq!(bytes, Some(b"\x1b[49;5;49u".to_vec()));
}

#[test]
fn bit2_shift_letter_appends_uppercase_alt_keycode() {
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES | KittyKbdFlags::REPORT_ALTERNATE_KEYS;
    let bytes = encode_no_app_cursor(&lit("A"), Some("A"), Modifiers::SHIFT, true, flags);
    assert_eq!(bytes, Some(b"\x1b[97:65;2u".to_vec()));
}

#[test]
fn bit2_unshifted_letter_omits_alt() {
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES | KittyKbdFlags::REPORT_ALTERNATE_KEYS;
    let bytes = encode_no_app_cursor(&lit("a"), Some("a"), Modifiers::empty(), true, flags);
    assert_eq!(bytes, Some(b"\x1b[97u".to_vec()));
}

#[test]
fn bit2_non_letter_shift_omits_alt() {
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES | KittyKbdFlags::REPORT_ALTERNATE_KEYS;
    let bytes = encode_no_app_cursor(&lit("!"), Some("!"), Modifiers::SHIFT, true, flags);
    assert_eq!(bytes, Some(b"\x1b[33;2u".to_vec()));
}

#[test]
fn bit2_release_drops_alt_subparam() {
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES
        | KittyKbdFlags::REPORT_ALTERNATE_KEYS
        | KittyKbdFlags::REPORT_EVENT_TYPES;
    let bytes = encode_no_app_cursor(&lit("A"), Some("A"), Modifiers::SHIFT, false, flags);
    assert_eq!(bytes, Some(b"\x1b[97;2:3u".to_vec()));
}

#[test]
fn bit3_release_under_event_types_emits_csi_u_with_event_subparam() {
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES | KittyKbdFlags::REPORT_EVENT_TYPES;
    let bytes = encode_no_app_cursor(&lit("a"), Some("a"), Modifiers::empty(), false, flags);
    assert_eq!(bytes, Some(b"\x1b[97;1:3u".to_vec()));
}

#[test]
fn option_composed_characters_arrive_as_typed_text() {
    let none = Modifiers::empty();
    for flags in [KittyKbdFlags::empty(), KittyKbdFlags::DISAMBIGUATE] {
        for typed in ["@", "{", "\u{a0}"] {
            let bytes = encode_no_app_cursor(&lit(typed), Some(typed), none, true, flags);
            assert_eq!(
                bytes,
                Some(typed.as_bytes().to_vec()),
                "{typed:?} {flags:?}"
            );
        }
    }
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES | KittyKbdFlags::REPORT_EVENT_TYPES;
    let press = encode_no_app_cursor(&lit("@"), Some("@"), none, true, flags);
    let release = encode_no_app_cursor(&lit("@"), None, none, false, flags);
    assert_eq!(press, Some(b"\x1b[64u".to_vec()));
    assert_eq!(release, Some(b"\x1b[64;1:3u".to_vec()));
}

#[test]
fn multi_codepoint_associated_text_uses_colon_separator() {
    let flags = KittyKbdFlags::DISAMBIGUATE | KittyKbdFlags::REPORT_ASSOCIATED_TEXT;
    let bytes = encode_no_app_cursor(&lit("a"), Some("AB"), Modifiers::CONTROL, true, flags);
    assert_eq!(bytes, Some(b"\x1b[97;5;65:66u".to_vec()));
}

// modifyOtherKeys: a program that could not enable the Kitty protocol
// (Claude Code gates it on a TERM_PROGRAM allowlist) falls back to
// level 2 and expects Shift+Enter as a distinct sequence (REQ-506).

#[test]
fn shift_enter_under_mok_level_2_emits_csi_13_2_u() {
    let bytes = encode_mok(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::SHIFT,
        ModifyOtherKeys::Level2,
    );
    assert_eq!(bytes, Some(b"\x1b[13;2u".to_vec()));
}

#[test]
fn shift_enter_under_mok_level_1_stays_carriage_return() {
    let bytes = encode_mok(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::SHIFT,
        ModifyOtherKeys::Level1,
    );
    assert_eq!(bytes, Some(b"\r".to_vec()));
}

#[test]
fn shift_enter_under_mok_level_0_stays_carriage_return() {
    let bytes = encode_mok(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::SHIFT,
        ModifyOtherKeys::Off,
    );
    assert_eq!(bytes, Some(b"\r".to_vec()));
}

#[test]
fn bare_enter_under_mok_level_2_stays_carriage_return() {
    let bytes = encode_mok(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::empty(),
        ModifyOtherKeys::Level2,
    );
    assert_eq!(bytes, Some(b"\r".to_vec()));
}

#[test]
fn bare_escape_under_mok_level_2_stays_esc() {
    let bytes = encode_mok(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::empty(),
        ModifyOtherKeys::Level2,
    );
    assert_eq!(bytes, Some(vec![0x1b]));
}

#[test]
fn modified_escape_under_mok_level_2_emits_csi_27_u() {
    let bytes = encode_mok(
        &Key::Named(NamedKey::Escape),
        None,
        Modifiers::CONTROL,
        ModifyOtherKeys::Level2,
    );
    assert_eq!(bytes, Some(b"\x1b[27;5u".to_vec()));
}

#[test]
fn ctrl_c_under_mok_level_1_keeps_its_control_byte() {
    let bytes = encode_mok(
        &lit("c"),
        Some("c"),
        Modifiers::CONTROL,
        ModifyOtherKeys::Level1,
    );
    assert_eq!(bytes, Some(vec![0x03]));
}

#[test]
fn ctrl_c_under_mok_level_2_routes_csi_u() {
    let bytes = encode_mok(
        &lit("c"),
        Some("c"),
        Modifiers::CONTROL,
        ModifyOtherKeys::Level2,
    );
    assert_eq!(bytes, Some(b"\x1b[99;5u".to_vec()));
}

#[test]
fn ctrl_digit_under_mok_level_1_routes_csi_u() {
    let bytes = encode_mok(
        &lit("1"),
        Some("1"),
        Modifiers::CONTROL,
        ModifyOtherKeys::Level1,
    );
    assert_eq!(bytes, Some(b"\x1b[49;5u".to_vec()));
}

#[test]
fn alt_letter_under_mok_level_1_keeps_meta_prefix() {
    let bytes = encode_mok(
        &lit("b"),
        Some("b"),
        Modifiers::ALT,
        ModifyOtherKeys::Level1,
    );
    assert_eq!(bytes, Some(vec![0x1b, b'b']));
}

#[test]
fn alt_letter_under_mok_level_2_routes_csi_u() {
    let bytes = encode_mok(
        &lit("b"),
        Some("b"),
        Modifiers::ALT,
        ModifyOtherKeys::Level2,
    );
    assert_eq!(bytes, Some(b"\x1b[98;3u".to_vec()));
}

#[test]
fn shift_only_letter_under_mok_level_2_stays_shifted_char() {
    let bytes = encode_mok(
        &lit("A"),
        Some("A"),
        Modifiers::SHIFT,
        ModifyOtherKeys::Level2,
    );
    assert_eq!(bytes, Some(b"A".to_vec()));
}

#[test]
fn ctrl_tab_backspace_space_under_mok_level_2_route_csi_u() {
    let cases: [(NamedKey, &[u8]); 3] = [
        (NamedKey::Tab, b"\x1b[9;5u"),
        (NamedKey::Backspace, b"\x1b[127;5u"),
        (NamedKey::Space, b"\x1b[32;5u"),
    ];
    for (k, expected) in cases {
        let bytes = encode_mok(
            &Key::Named(k),
            None,
            Modifiers::CONTROL,
            ModifyOtherKeys::Level2,
        );
        assert_eq!(bytes.as_deref(), Some(expected), "{k:?}");
    }
}

#[test]
fn shift_tab_under_mok_level_2_keeps_csi_z() {
    let bytes = encode_mok(
        &Key::Named(NamedKey::Tab),
        None,
        Modifiers::SHIFT,
        ModifyOtherKeys::Level2,
    );
    assert_eq!(bytes, Some(b"\x1b[Z".to_vec()));
}

#[test]
fn modified_arrow_under_mok_stays_xterm_csi_form() {
    let bytes = encode_mok(
        &Key::Named(NamedKey::ArrowRight),
        None,
        Modifiers::CONTROL,
        ModifyOtherKeys::Level2,
    );
    assert_eq!(bytes, Some(b"\x1b[1;5C".to_vec()));
}

#[test]
fn kitty_flags_supersede_modify_other_keys() {
    let bytes = encode(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::SHIFT,
        /* is_press = */ true,
        KittyKbdFlags::REPORT_EVENT_TYPES,
        /* modify_other_keys = */ ModifyOtherKeys::Level2,
        /* application_cursor = */ false,
        /* application_keypad = */ false,
        /* win32_input_mode = */ false,
        /* key_location = */ KeyLocation::Standard,
    );
    assert_eq!(bytes, Some(b"\r".to_vec()));
}

#[test]
fn mok_release_events_produce_nothing() {
    let bytes = encode(
        &Key::Named(NamedKey::Enter),
        None,
        Modifiers::SHIFT,
        false,
        KittyKbdFlags::empty(),
        ModifyOtherKeys::Level2,
        false,
        false,
        false,
        KeyLocation::Standard,
    );
    assert_eq!(bytes, None);
}

fn kitty(
    key: &Key,
    text: Option<&str>,
    mods: Modifiers,
    kind: KeyEventKind,
    flags: KittyKbdFlags,
    application_cursor: bool,
) -> Option<Vec<u8>> {
    super::encode(
        key,
        text,
        mods,
        kind,
        flags,
        ModifyOtherKeys::Off,
        application_cursor,
        /* application_keypad = */ false,
        /* win32_input_mode = */ false,
        KeyLocation::Standard,
        Alternates::default(),
    )
}

fn f(n: u8) -> Key {
    Key::Named(NamedKey::F(FKey::lit(n)))
}

#[test]
fn legacy_ctrl_alt_with_a_key_ctrl_leaves_untouched_sends_esc_and_the_key() {
    for s in ["0", "1", "9", "`", "-", "=", ";", "'", ",", "."] {
        let bytes = encode_no_app_cursor(
            &lit(s),
            Some(s),
            Modifiers::CONTROL | Modifiers::ALT,
            true,
            KittyKbdFlags::empty(),
        );
        assert_eq!(bytes, Some(format!("\x1b{s}").into_bytes()), "Ctrl+Alt+{s}");
    }
}

#[test]
fn legacy_ctrl_tilde_maps_to_rs() {
    let bytes = encode_no_app_cursor(
        &lit("~"),
        Some("~"),
        Modifiers::CONTROL | Modifiers::SHIFT,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(vec![0x1e]));
}

#[test]
fn legacy_modifier_combinations_outside_the_text_key_table_are_csi_u() {
    let ctrl_shift = Modifiers::CONTROL | Modifiers::SHIFT;
    for (s, mods, expected) in [
        ("A", ctrl_shift, "\x1b[97;6u"),
        ("I", ctrl_shift, "\x1b[105;6u"),
        ("a", Modifiers::SUPER, "\x1b[97;9u"),
        ("3", Modifiers::SUPER, "\x1b[51;9u"),
        (";", Modifiers::SUPER, "\x1b[59;9u"),
        ("i", Modifiers::CONTROL | Modifiers::SUPER, "\x1b[105;13u"),
        ("A", ctrl_shift | Modifiers::ALT, "\x1b[97;8u"),
    ] {
        let bytes = encode_no_app_cursor(&lit(s), Some(s), mods, true, KittyKbdFlags::empty());
        assert_eq!(bytes, Some(expected.as_bytes().to_vec()), "{mods:?}+{s}");
    }
}

#[test]
fn legacy_shift_on_a_symbol_is_already_in_the_shifted_character() {
    for (s, mods, expected) in [
        ("#", Modifiers::CONTROL | Modifiers::SHIFT, &b"#"[..]),
        ("?", Modifiers::CONTROL | Modifiers::SHIFT, &[0x7f][..]),
        (
            "#",
            Modifiers::CONTROL | Modifiers::SHIFT | Modifiers::ALT,
            &b"\x1b#"[..],
        ),
        ("A", Modifiers::SHIFT | Modifiers::ALT, &b"\x1bA"[..]),
    ] {
        let bytes = encode_no_app_cursor(&lit(s), Some(s), mods, true, KittyKbdFlags::empty());
        assert_eq!(bytes.as_deref(), Some(expected), "{mods:?}+{s}");
    }
}

#[test]
fn legacy_shift_alt_tab_meta_prefixes_csi_z() {
    let bytes = encode_no_app_cursor(
        &Key::Named(NamedKey::Tab),
        None,
        Modifiers::SHIFT | Modifiers::ALT,
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bytes, Some(b"\x1b\x1b[Z".to_vec()));
}

#[test]
fn modified_f3_is_csi_13_tilde_never_a_cursor_position_report() {
    for flags in [KittyKbdFlags::empty(), KittyKbdFlags::DISAMBIGUATE] {
        for (mods, expected) in [
            (Modifiers::SHIFT, "\x1b[13;2~"),
            (Modifiers::ALT, "\x1b[13;3~"),
            (Modifiers::CONTROL, "\x1b[13;5~"),
        ] {
            let bytes = encode_no_app_cursor(&f(3), None, mods, true, flags);
            assert_eq!(
                bytes,
                Some(expected.as_bytes().to_vec()),
                "{flags:?} {mods:?}"
            );
        }
    }
    let bare = encode_no_app_cursor(
        &f(3),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
    );
    assert_eq!(bare, Some(b"\x1bOR".to_vec()));
}

#[test]
fn disambiguate_sends_functional_keys_in_csi_form_only() {
    for application_cursor in [false, true] {
        for (key, expected) in [
            (f(1), "\x1b[P"),
            (f(2), "\x1b[Q"),
            (f(3), "\x1b[13~"),
            (f(4), "\x1b[S"),
            (Key::Named(NamedKey::Home), "\x1b[H"),
            (Key::Named(NamedKey::End), "\x1b[F"),
            (Key::Named(NamedKey::ArrowUp), "\x1b[A"),
            (Key::Named(NamedKey::PageUp), "\x1b[5~"),
        ] {
            let bytes = kitty(
                &key,
                None,
                Modifiers::empty(),
                KeyEventKind::Press,
                KittyKbdFlags::DISAMBIGUATE,
                application_cursor,
            );
            assert_eq!(
                bytes,
                Some(expected.as_bytes().to_vec()),
                "{key:?} DECCKM={application_cursor}"
            );
        }
    }
}

#[test]
fn f13_and_above_take_their_functional_codes_in_every_mode() {
    let under_flags = |key: &Key, mods| {
        kitty(
            key,
            None,
            mods,
            KeyEventKind::Press,
            KittyKbdFlags::DISAMBIGUATE,
            false,
        )
    };
    assert_eq!(
        under_flags(&f(13), Modifiers::empty()),
        Some(b"\x1b[57376u".to_vec())
    );
    assert_eq!(
        under_flags(&f(35), Modifiers::SHIFT),
        Some(b"\x1b[57398;2u".to_vec())
    );
    let legacy = encode_no_app_cursor(&f(13), None, Modifiers::CTRL, true, KittyKbdFlags::empty());
    assert_eq!(legacy, Some(b"\x1b[57376;5u".to_vec()));
}

#[test]
fn functional_keys_report_repeat_and_release_under_event_types() {
    let flags = KittyKbdFlags::DISAMBIGUATE | KittyKbdFlags::REPORT_EVENT_TYPES;
    for (key, mods, kind, expected) in [
        (
            f(5),
            Modifiers::empty(),
            KeyEventKind::Release,
            "\x1b[15;1:3~",
        ),
        (
            f(5),
            Modifiers::empty(),
            KeyEventKind::Repeat,
            "\x1b[15;1:2~",
        ),
        (
            f(1),
            Modifiers::empty(),
            KeyEventKind::Release,
            "\x1b[1;1:3P",
        ),
        (
            Key::Named(NamedKey::ArrowUp),
            Modifiers::empty(),
            KeyEventKind::Release,
            "\x1b[1;1:3A",
        ),
        (
            Key::Named(NamedKey::Insert),
            Modifiers::SHIFT,
            KeyEventKind::Release,
            "\x1b[2;2:3~",
        ),
    ] {
        let bytes = kitty(&key, None, mods, kind, flags, false);
        assert_eq!(
            bytes,
            Some(expected.as_bytes().to_vec()),
            "{key:?} {kind:?}"
        );
    }
}

#[test]
fn event_types_without_disambiguate_still_tag_functional_keys() {
    let bytes = kitty(
        &f(5),
        None,
        Modifiers::empty(),
        KeyEventKind::Release,
        KittyKbdFlags::REPORT_EVENT_TYPES,
        false,
    );
    assert_eq!(bytes, Some(b"\x1b[15;1:3~".to_vec()));
}

#[test]
fn text_keys_report_no_repeat_or_release_without_report_all_keys() {
    let flags = KittyKbdFlags::DISAMBIGUATE | KittyKbdFlags::REPORT_EVENT_TYPES;
    let release = kitty(
        &lit("a"),
        Some("a"),
        Modifiers::empty(),
        KeyEventKind::Release,
        flags,
        false,
    );
    assert_eq!(release, None);
    let repeat = kitty(
        &lit("a"),
        Some("a"),
        Modifiers::empty(),
        KeyEventKind::Repeat,
        flags,
        false,
    );
    assert_eq!(repeat, Some(b"a".to_vec()));
}

#[test]
fn associated_text_that_is_a_control_code_is_left_out() {
    let flags = KittyKbdFlags::REPORT_ALL_AS_ESCAPES | KittyKbdFlags::REPORT_ASSOCIATED_TEXT;
    for (key, text, expected) in [
        (Key::Named(NamedKey::Enter), "\r", "\x1b[13u"),
        (Key::Named(NamedKey::Tab), "\t", "\x1b[9u"),
        (Key::Named(NamedKey::Backspace), "\x7f", "\x1b[127u"),
        (Key::Named(NamedKey::Escape), "\x1b", "\x1b[27u"),
    ] {
        let bytes = kitty(
            &key,
            Some(text),
            Modifiers::empty(),
            KeyEventKind::Press,
            flags,
            false,
        );
        assert_eq!(bytes, Some(expected.as_bytes().to_vec()), "{key:?}");
    }
    let ctrl_a = kitty(
        &lit("a"),
        Some("\u{1}"),
        Modifiers::CONTROL,
        KeyEventKind::Press,
        flags,
        false,
    );
    assert_eq!(ctrl_a, Some(b"\x1b[97;5u".to_vec()));
}

#[test]
fn disambiguate_reports_a_non_ascii_key_held_with_ctrl_by_its_lowercase_codepoint() {
    let flags = KittyKbdFlags::DISAMBIGUATE;
    let ctrl = kitty(
        &lit("с"),
        Some("с"),
        Modifiers::CONTROL,
        KeyEventKind::Press,
        flags,
        false,
    );
    assert_eq!(ctrl, Some(b"\x1b[1089;5u".to_vec()));
    let ctrl_shift = kitty(
        &lit("С"),
        Some("С"),
        Modifiers::CONTROL | Modifiers::SHIFT,
        KeyEventKind::Press,
        flags,
        false,
    );
    assert_eq!(ctrl_shift, Some(b"\x1b[1089;6u".to_vec()));
    let plain = kitty(
        &lit("с"),
        Some("с"),
        Modifiers::empty(),
        KeyEventKind::Press,
        flags,
        false,
    );
    assert_eq!(plain, Some("с".as_bytes().to_vec()));
}

/// A string of at most `cap` UTF-8 bytes, which is what admission
/// lets through for a character or its composed text.
fn capped_utf8(cap: usize) -> impl proptest::strategy::Strategy<Value = String> {
    use proptest::strategy::Strategy as _;
    proptest::collection::vec(proptest::char::any(), 0..=cap).prop_map(move |chars| {
        let mut out = String::new();
        for c in chars {
            if out.len() + c.len_utf8() > cap {
                break;
            }
            out.push(c);
        }
        out
    })
}

fn every_named_key() -> Vec<NamedKey> {
    let mut keys = vec![
        NamedKey::Enter,
        NamedKey::Tab,
        NamedKey::Escape,
        NamedKey::Space,
        NamedKey::Backspace,
        NamedKey::Insert,
        NamedKey::Delete,
        NamedKey::Home,
        NamedKey::End,
        NamedKey::PageUp,
        NamedKey::PageDown,
        NamedKey::ArrowUp,
        NamedKey::ArrowDown,
        NamedKey::ArrowLeft,
        NamedKey::ArrowRight,
    ];
    keys.extend((1..=35).map(|n| NamedKey::F(FKey::lit(n))));
    keys.extend([
        NamedKey::CapsLock,
        NamedKey::ScrollLock,
        NamedKey::NumLock,
        NamedKey::PrintScreen,
        NamedKey::Pause,
        NamedKey::Menu,
        NamedKey::Begin,
        NamedKey::MediaPlay,
        NamedKey::MediaPause,
        NamedKey::MediaPlayPause,
        NamedKey::MediaStop,
        NamedKey::MediaFastForward,
        NamedKey::MediaRewind,
        NamedKey::MediaTrackNext,
        NamedKey::MediaTrackPrevious,
        NamedKey::MediaRecord,
        NamedKey::VolumeDown,
        NamedKey::VolumeUp,
        NamedKey::VolumeMute,
        NamedKey::Shift,
        NamedKey::Control,
        NamedKey::Alt,
        NamedKey::Super,
        NamedKey::Hyper,
        NamedKey::Meta,
        NamedKey::IsoLevel3Shift,
        NamedKey::IsoLevel5Shift,
    ]);
    keys
}

proptest::proptest! {

    /// `MAX_KEY_REPORT_BYTES` is what admission reserves before the
    /// mode is known, so no mode may encode past it.
    #[test]
    fn no_mode_encodes_a_capped_key_past_the_reserved_report_size(
        key_idx in 0_usize..79,
        character in capped_utf8(felis_protocol::limits::MAX_KEY_CHARACTER_BYTES),
        text in proptest::option::of(capped_utf8(
            felis_protocol::limits::MAX_KEY_TEXT_BYTES,
        )),
        mods_bits in 0_u8..16,
        kind_idx in 0_usize..3,
        kbd in proptest::num::u8::ANY,
        mok_idx in 0_usize..3,
        application_cursor in proptest::bool::ANY,
        application_keypad in proptest::bool::ANY,
        win32_input_mode in proptest::bool::ANY,
        location_idx in 0_usize..4,
        unshifted in proptest::option::of(proptest::char::any()),
        base_layout in proptest::option::of(proptest::char::any()),
    ) {
        let named = every_named_key();
        let key = match key_idx {
            i if i < named.len() => Key::Named(named[i]),
            i if i == named.len() => Key::Character(character),
            _ => Key::Other,
        };
        let kind = match kind_idx {
            0 => KeyEventKind::Press,
            1 => KeyEventKind::Repeat,
            _ => KeyEventKind::Release,
        };
        let location = match location_idx {
            0 => KeyLocation::Standard,
            1 => KeyLocation::Left,
            2 => KeyLocation::Right,
            _ => KeyLocation::Numpad,
        };
        let modify_other_keys = match mok_idx {
            0 => ModifyOtherKeys::Off,
            1 => ModifyOtherKeys::Level1,
            _ => ModifyOtherKeys::Level2,
        };
        let encoded = super::encode(
            &key,
            text.as_deref(),
            Modifiers::from_bits_truncate(mods_bits),
            kind,
            KittyKbdFlags::from_bits_truncate(kbd),
            modify_other_keys,
            application_cursor,
            application_keypad,
            win32_input_mode,
            location,
            Alternates {
                unshifted,
                base_layout,
            },
        );
        let len = encoded.as_ref().map_or(0, Vec::len);
        proptest::prop_assert!(
            len <= felis_protocol::limits::MAX_KEY_REPORT_BYTES,
            "{key:?} under kbd={kbd} mok={modify_other_keys:?} win32={win32_input_mode} \
                 encoded to {len} bytes, past the reserved \
                 {}",
            felis_protocol::limits::MAX_KEY_REPORT_BYTES,
        );
    }

    #[test]
    fn encode_named_total_across_modifiers_and_modes(
        key_idx in 0_usize..15,
        shift in proptest::bool::ANY,
        alt in proptest::bool::ANY,
        ctrl in proptest::bool::ANY,
        sup in proptest::bool::ANY,
        kbd in proptest::num::u8::ANY,
        mok_idx in 0_usize..3,
        app_cursor in proptest::bool::ANY,
        is_press in proptest::bool::ANY,
    ) {
        let key = match key_idx {
            0 => NamedKey::ArrowUp,
            1 => NamedKey::ArrowDown,
            2 => NamedKey::ArrowLeft,
            3 => NamedKey::ArrowRight,
            4 => NamedKey::Home,
            5 => NamedKey::End,
            6 => NamedKey::PageUp,
            7 => NamedKey::PageDown,
            8 => NamedKey::Insert,
            9 => NamedKey::Delete,
            10 => NamedKey::F(FKey::lit(1)),
            11 => NamedKey::F(FKey::lit(4)),
            12 => NamedKey::F(FKey::lit(5)),
            13 => NamedKey::F(FKey::lit(12)),
            _ => NamedKey::Escape,
        };
        let mut mods = Modifiers::empty();
        if shift { mods |= Modifiers::SHIFT; }
        if alt { mods |= Modifiers::ALT; }
        if ctrl { mods |= Modifiers::CONTROL; }
        if sup { mods |= Modifiers::SUPER; }
        let mok = match mok_idx {
            0 => ModifyOtherKeys::Off,
            1 => ModifyOtherKeys::Level1,
            _ => ModifyOtherKeys::Level2,
        };
        drop(encode(
            &Key::Named(key),
            None,
            mods,
            is_press,
            KittyKbdFlags::from_bits_truncate(kbd),
            mok,
            app_cursor,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        ));
    }

    #[test]
    fn bare_letter_cursor_keys_pick_intro_byte_by_decckm(
        key_idx in 0_usize..6,
        app_cursor in proptest::bool::ANY,
    ) {
        let key = match key_idx {
            0 => NamedKey::ArrowUp,
            1 => NamedKey::ArrowDown,
            2 => NamedKey::ArrowLeft,
            3 => NamedKey::ArrowRight,
            4 => NamedKey::Home,
            _ => NamedKey::End,
        };
        let bytes = encode(
            &Key::Named(key),
            None,
            Modifiers::empty(),
            /* is_press = */ true,
            /* kitty_kbd_flags = */ KittyKbdFlags::empty(),
            /* modify_other_keys = */ ModifyOtherKeys::Off,
            app_cursor,
            /* application_keypad = */ false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        )
        .expect("named cursor key always encodes");
        let intro = if app_cursor { 0x4f } else { 0x5b }; // 'O' or '['
        proptest::prop_assert_eq!(bytes[0], 0x1b);
        proptest::prop_assert_eq!(bytes[1], intro, "intro byte under DECCKM={}", app_cursor);
        proptest::prop_assert_eq!(bytes.len(), 3, "bare form is exactly 3 bytes");
    }

    /// xterm's modified form is the bare form with the modifier
    /// parameter spliced in: the family and the final byte come from
    /// the bare tables, so only the parameter is new. DECCKM swings
    /// the bare form alone.
    #[test]
    fn modified_named_keys_splice_the_modifier_into_the_bare_form(
        key_idx in 0_usize..14,
        shift in proptest::bool::ANY,
        alt in proptest::bool::ANY,
        ctrl in proptest::bool::ANY,
        sup in proptest::bool::ANY,
        app_cursor in proptest::bool::ANY,
    ) {
        proptest::prop_assume!(shift || alt || ctrl || sup);
        let named = match key_idx {
            0 => NamedKey::ArrowUp,
            1 => NamedKey::ArrowDown,
            2 => NamedKey::ArrowLeft,
            3 => NamedKey::ArrowRight,
            4 => NamedKey::Home,
            5 => NamedKey::End,
            6 => NamedKey::PageUp,
            7 => NamedKey::PageDown,
            8 => NamedKey::Insert,
            9 => NamedKey::Delete,
            10 => NamedKey::F(FKey::lit(1)),
            11 => NamedKey::F(FKey::lit(4)),
            12 => NamedKey::F(FKey::lit(5)),
            _ => NamedKey::F(FKey::lit(12)),
        };
        let key = Key::Named(named);
        let mut mods = Modifiers::empty();
        if shift { mods |= Modifiers::SHIFT; }
        if alt { mods |= Modifiers::ALT; }
        if ctrl { mods |= Modifiers::CONTROL; }
        if sup { mods |= Modifiers::SUPER; }

        let bare = encode_no_app_cursor(&key, None, Modifiers::empty(), true, KittyKbdFlags::empty())
            .expect("every key in the xterm tables encodes bare");
        let modified = encode_no_app_cursor(&key, None, mods, true, KittyKbdFlags::empty())
            .expect("every key in the xterm tables encodes modified");
        let under_decckm = encode(
            &key,
            None,
            mods,
            true,
            KittyKbdFlags::empty(),
            ModifyOtherKeys::Off,
            app_cursor,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        );
        proptest::prop_assert_eq!(under_decckm.as_deref(), Some(&modified[..]));

        let m = mod_bits(mods) + 1;
        let final_byte = *bare.last().expect("a non-empty encoding");
        let leading = if final_byte == b'~' {
            String::from_utf8(bare[2..bare.len() - 1].to_vec()).expect("digits")
        } else {
            "1".to_owned()
        };
        let expected = format!("\x1b[{leading};{m}{}", char::from(final_byte));
        proptest::prop_assert_eq!(
            String::from_utf8_lossy(&modified),
            expected,
        );
    }

    #[test]
    fn modified_letter_cursor_keys_stay_csi_under_decckm(
        key_idx in 0_usize..6,
        shift in proptest::bool::ANY,
        alt in proptest::bool::ANY,
        ctrl in proptest::bool::ANY,
        app_cursor in proptest::bool::ANY,
    ) {
        proptest::prop_assume!(shift || alt || ctrl);
        let key = match key_idx {
            0 => NamedKey::ArrowUp,
            1 => NamedKey::ArrowDown,
            2 => NamedKey::ArrowLeft,
            3 => NamedKey::ArrowRight,
            4 => NamedKey::Home,
            _ => NamedKey::End,
        };
        let mut mods = Modifiers::empty();
        if shift { mods |= Modifiers::SHIFT; }
        if alt { mods |= Modifiers::ALT; }
        if ctrl { mods |= Modifiers::CONTROL; }
        let bytes = encode(
            &Key::Named(key),
            None,
            mods,
            true,
            KittyKbdFlags::empty(),
            ModifyOtherKeys::Off,
            app_cursor,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        )
        .expect("named cursor key always encodes");
        proptest::prop_assert!(
            bytes.starts_with(b"\x1b[1;"),
            "modified letter-final must stay CSI even under DECCKM, got {:?}",
            bytes
        );
    }

    #[test]
    fn non_letter_cursor_keys_unaffected_by_decckm(
        key_idx in 0_usize..10,
    ) {
        let key = match key_idx {
            0 => NamedKey::PageUp,
            1 => NamedKey::PageDown,
            2 => NamedKey::Insert,
            3 => NamedKey::Delete,
            4 => NamedKey::F(FKey::lit(1)),
            5 => NamedKey::F(FKey::lit(4)),
            6 => NamedKey::F(FKey::lit(5)),
            7 => NamedKey::F(FKey::lit(8)),
            8 => NamedKey::F(FKey::lit(11)),
            _ => NamedKey::F(FKey::lit(12)),
        };
        let off = encode(
            &Key::Named(key),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
            ModifyOtherKeys::Off,
            false,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        )
        .expect("encode never None for these named keys");
        let on = encode(
            &Key::Named(key),
            None,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
            ModifyOtherKeys::Off,
            true,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        )
        .expect("encode never None for these named keys");
        proptest::prop_assert_eq!(
            off, on,
            "DECCKM must not change tilde-final / F1-F4 byte shape"
        );
    }

    #[test]
    fn alt_ascii_press_meta_prefixes_when_super_off(
        byte in 0x21_u8..=0x7e_u8,
        shift in proptest::bool::ANY,
        ctrl in proptest::bool::ANY,
    ) {
        let s = std::str::from_utf8(&[byte]).unwrap().to_owned();
        let mut mods = Modifiers::ALT;
        if shift { mods |= Modifiers::SHIFT; }
        if ctrl { mods |= Modifiers::CONTROL; }
        let key = Key::Character(s.clone());
        let bytes = encode_no_app_cursor(&key, Some(s.as_str()), mods, true, KittyKbdFlags::empty())
            .expect("printable ASCII always encodes under Alt");
        if ctrl && shift && byte.is_ascii_alphabetic() {
            proptest::prop_assert!(bytes.starts_with(b"\x1b["), "Ctrl+Shift+Alt+letter is CSI u");
        } else {
            proptest::prop_assert_eq!(
                bytes[0], 0x1b,
                "Alt+ASCII byte={} mods={:?} must meta-prefix", byte, mods
            );
            proptest::prop_assert_eq!(bytes.len(), 2, "meta-prefixed shape is exactly 2 bytes");
        }
    }

    #[test]
    fn legacy_super_with_a_letter_is_csi_u_with_the_lowercase_code(
        byte in 0x41_u8..=0x5a_u8, // 'A'..='Z'
        shift in proptest::bool::ANY,
        alt in proptest::bool::ANY,
        ctrl in proptest::bool::ANY,
        lowercase in proptest::bool::ANY,
    ) {
        let c = if lowercase { byte.to_ascii_lowercase() } else { byte };
        let s = char::from(c).to_string();
        let mut mods = Modifiers::SUPER;
        if shift { mods |= Modifiers::SHIFT; }
        if alt { mods |= Modifiers::ALT; }
        if ctrl { mods |= Modifiers::CONTROL; }
        let bytes = encode_no_app_cursor(&lit(&s), Some(&s), mods, true, KittyKbdFlags::empty());
        let expected = format!("\x1b[{};{}u", byte.to_ascii_lowercase(), mod_bits(mods) + 1);
        proptest::prop_assert_eq!(bytes, Some(expected.into_bytes()));
    }

    #[test]
    fn alt_named_press_meta_prefixes_when_super_off(
        key_idx in 0_usize..4,
        shift in proptest::bool::ANY,
        ctrl in proptest::bool::ANY,
    ) {
        let key = match key_idx {
            0 => NamedKey::Backspace,
            1 => NamedKey::Space,
            2 => NamedKey::Escape,
            _ => NamedKey::Tab,
        };
        let mut mods = Modifiers::ALT;
        if shift { mods |= Modifiers::SHIFT; }
        if ctrl { mods |= Modifiers::CONTROL; }
        if (matches!(key, NamedKey::Tab) || ctrl) && shift {
            return Ok(());
        }
        let bytes = encode_no_app_cursor(&Key::Named(key), None, mods, true, KittyKbdFlags::empty())
            .expect("named-key arms always encode");
        proptest::prop_assert_eq!(
            bytes[0], 0x1b,
            "Alt+{:?} mods={:?} must meta-prefix", key, mods
        );
        proptest::prop_assert_eq!(
            bytes.len(), 2,
            "Alt+named bare-body shape is exactly 2 bytes (ESC + body)"
        );
    }

    #[test]
    fn mok_bare_keys_match_legacy_across_levels(
        key_idx in 0_usize..16,
        level_idx in 0_usize..3,
    ) {
        let level = match level_idx {
            0 => ModifyOtherKeys::Off,
            1 => ModifyOtherKeys::Level1,
            _ => ModifyOtherKeys::Level2,
        };
        let key = match key_idx {
            0 => Key::Named(NamedKey::Enter),
            1 => Key::Named(NamedKey::Tab),
            2 => Key::Named(NamedKey::Backspace),
            3 => Key::Named(NamedKey::Space),
            4 => Key::Named(NamedKey::Escape),
            5 => Key::Named(NamedKey::ArrowUp),
            6 => Key::Named(NamedKey::Home),
            7 => Key::Named(NamedKey::PageUp),
            8 => Key::Named(NamedKey::F(FKey::lit(1))),
            9 => Key::Named(NamedKey::F(FKey::lit(5))),
            10 => lit("a"),
            11 => lit("Z"),
            12 => lit("1"),
            13 => lit("."),
            14 => lit(" "),
            _ => lit("/"),
        };
        let text = if let Key::Character(s) = &key { Some(s.as_str()) } else { None };
        let legacy = encode(
            &key,
            text,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
            ModifyOtherKeys::Off,
            false,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        );
        let with_mok = encode(
            &key,
            text,
            Modifiers::empty(),
            true,
            KittyKbdFlags::empty(),
            level,
            false,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        );
        proptest::prop_assert_eq!(
            legacy, with_mok,
            "bare {:?} must be identical under modifyOtherKeys level {:?}", key, level
        );
    }

    #[test]
    fn mok_level_2_enter_modifier_param_matches_formula(
        shift in proptest::bool::ANY,
        alt in proptest::bool::ANY,
        ctrl in proptest::bool::ANY,
        sup in proptest::bool::ANY,
    ) {
        proptest::prop_assume!(shift || alt || ctrl || sup);
        let mut mods = Modifiers::empty();
        let mut bits = 0u32;
        if shift { mods |= Modifiers::SHIFT; bits |= 1; }
        if alt { mods |= Modifiers::ALT; bits |= 2; }
        if ctrl { mods |= Modifiers::CONTROL; bits |= 4; }
        if sup { mods |= Modifiers::SUPER; bits |= 8; }
        let bytes = encode_mok(&Key::Named(NamedKey::Enter), None, mods, ModifyOtherKeys::Level2)
            .expect("modified Enter always encodes under level 2");
        let expected = format!("\x1b[13;{}u", bits + 1).into_bytes();
        proptest::prop_assert_eq!(bytes, expected);
    }

    #[test]
    fn nonzero_kitty_flags_make_mok_a_noop(
        key_idx in 0_usize..6,
        kbd in 1_u8..=KittyKbdFlags::all().bits(),
        shift in proptest::bool::ANY,
        ctrl in proptest::bool::ANY,
        is_press in proptest::bool::ANY,
    ) {
        let key = match key_idx {
            0 => Key::Named(NamedKey::Enter),
            1 => Key::Named(NamedKey::Tab),
            2 => Key::Named(NamedKey::Escape),
            3 => lit("c"),
            4 => lit("1"),
            _ => Key::Named(NamedKey::Space),
        };
        let mut mods = Modifiers::empty();
        if shift { mods |= Modifiers::SHIFT; }
        if ctrl { mods |= Modifiers::CONTROL; }
        let text = if let Key::Character(s) = &key { Some(s.as_str()) } else { None };
        let without = encode(
            &key,
            text,
            mods,
            is_press,
            KittyKbdFlags::from_bits_truncate(kbd),
            ModifyOtherKeys::Off,
            false,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        );
        let with = encode(
            &key,
            text,
            mods,
            is_press,
            KittyKbdFlags::from_bits_truncate(kbd),
            ModifyOtherKeys::Level2,
            false,
            false,
            /* win32_input_mode = */ false,
            KeyLocation::Standard,
        );
        proptest::prop_assert_eq!(
            without, with,
            "non-zero Kitty flags {} must make modifyOtherKeys a no-op", kbd
        );
    }
}

fn win32(key: &Key, text: Option<&str>, mods: Modifiers, is_press: bool) -> Option<Vec<u8>> {
    encode(
        key,
        text,
        mods,
        is_press,
        /* kitty_kbd_flags = */ KittyKbdFlags::empty(),
        /* modify_other_keys = */ ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ false,
        /* win32_input_mode = */ true,
        KeyLocation::Standard,
    )
}

#[test]
fn win32_input_letter_reports_vk_char_and_keydown() {
    let out = win32(
        &Key::Character("a".into()),
        Some("a"),
        Modifiers::empty(),
        true,
    );
    assert_eq!(out.as_deref(), Some(&b"\x1b[65;0;97;1;0;1_"[..]));
}

#[test]
fn win32_input_reports_release_with_keydown_zero() {
    let out = win32(
        &Key::Character("a".into()),
        Some("a"),
        Modifiers::empty(),
        false,
    );
    assert_eq!(out.as_deref(), Some(&b"\x1b[65;0;97;0;0;1_"[..]));
}

#[test]
fn win32_input_enter_carries_vk_return_and_cr() {
    let out = win32(&Key::Named(NamedKey::Enter), None, Modifiers::empty(), true);
    assert_eq!(out.as_deref(), Some(&b"\x1b[13;0;13;1;0;1_"[..]));
}

#[test]
fn win32_input_ctrl_c_sets_control_key_state() {
    let out = win32(
        &Key::Character("c".into()),
        Some("c"),
        Modifiers::CONTROL,
        true,
    );
    assert_eq!(out.as_deref(), Some(&b"\x1b[67;0;99;1;8;1_"[..]));
}

#[test]
fn win32_input_shift_sets_shift_pressed_bit() {
    let out = win32(
        &Key::Character("A".into()),
        Some("A"),
        Modifiers::SHIFT,
        true,
    );
    assert_eq!(out.as_deref(), Some(&b"\x1b[65;0;65;1;16;1_"[..]));
}

#[test]
fn win32_input_arrow_reports_vk_with_no_char() {
    let out = win32(
        &Key::Named(NamedKey::ArrowUp),
        None,
        Modifiers::empty(),
        true,
    );
    assert_eq!(out.as_deref(), Some(&b"\x1b[38;0;0;1;0;1_"[..]));
}

#[test]
fn win32_input_sends_each_unit_of_a_surrogate_pair_as_a_key_down() {
    for (mods, expected) in [
        (
            Modifiers::empty(),
            "\x1b[0;0;55357;1;0;1_\x1b[0;0;56832;1;0;1_",
        ),
        (
            Modifiers::SHIFT,
            "\x1b[0;0;55357;1;16;1_\x1b[0;0;56832;1;16;1_",
        ),
    ] {
        assert_eq!(
            win32(&lit("😀"), Some("😀"), mods, true),
            Some(expected.as_bytes().to_vec()),
            "{mods:?}",
        );
    }
}

#[test]
fn win32_input_release_of_a_surrogate_pair_emits_nothing() {
    for text in [Some("😀"), None] {
        assert_eq!(
            win32(&lit("😀"), text, Modifiers::empty(), false),
            None,
            "{text:?}",
        );
    }
}

#[test]
fn win32_input_sends_every_character_and_pairs_the_last_with_the_release() {
    assert_eq!(
        win32(&lit("x"), Some("^x"), Modifiers::empty(), true).as_deref(),
        Some(&b"\x1b[0;0;94;1;0;1_\x1b[88;0;120;1;0;1_"[..]),
    );
    for text in [Some("^x"), None] {
        assert_eq!(
            win32(&lit("x"), text, Modifiers::empty(), false).as_deref(),
            Some(&b"\x1b[88;0;0;0;0;1_"[..]),
            "{text:?}",
        );
    }
}

#[test]
fn win32_input_named_key_ends_its_text_with_its_own_record() {
    let enter = Key::Named(NamedKey::Enter);
    assert_eq!(
        win32(&enter, Some("^\r"), Modifiers::empty(), true).as_deref(),
        Some(&b"\x1b[0;0;94;1;0;1_\x1b[13;0;13;1;0;1_"[..]),
    );
    assert_eq!(
        win32(&enter, Some("^\r"), Modifiers::empty(), false).as_deref(),
        Some(&b"\x1b[13;0;13;0;0;1_"[..]),
    );
}

#[test]
fn win32_input_single_unit_text_reports_both_edges() {
    for (is_press, expected) in [
        (true, "\x1b[0;0;12354;1;0;1_"),
        (false, "\x1b[0;0;12354;0;0;1_"),
    ] {
        assert_eq!(
            win32(&lit("あ"), Some("あ"), Modifiers::empty(), is_press),
            Some(expected.as_bytes().to_vec()),
            "press: {is_press}",
        );
    }
}

/// F24 has a three-digit `Vk`, and DEL is the widest ASCII `Uc`.
#[test]
fn win32_input_longest_text_fills_the_reserved_report_size() {
    let text = "\x7f".repeat(felis_protocol::limits::MAX_KEY_TEXT_BYTES);
    let out = win32(
        &Key::Named(NamedKey::F(FKey::lit(24))),
        Some(&text),
        Modifiers::all(),
        true,
    );
    assert_eq!(
        out.map(|bytes| bytes.len()),
        Some(felis_protocol::limits::MAX_KEY_REPORT_BYTES),
    );
}

#[test]
fn win32_input_bare_modifier_emits_nothing() {
    assert_eq!(win32(&Key::Other, None, Modifiers::SHIFT, true), None);
}

#[test]
fn win32_input_supersedes_kitty_flags() {
    let out = encode(
        &Key::Character("a".into()),
        Some("a"),
        Modifiers::empty(),
        true,
        /* kitty_kbd_flags = */ KittyKbdFlags::DISAMBIGUATE,
        /* modify_other_keys = */ ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ false,
        /* win32_input_mode = */ true,
        KeyLocation::Standard,
    );
    assert_eq!(out.as_deref(), Some(&b"\x1b[65;0;97;1;0;1_"[..]));
}

const CTRL_SHIFT: Modifiers = Modifiers::CTRL.union(Modifiers::SHIFT);
const DISAMBIGUATE_ALTERNATES: KittyKbdFlags =
    KittyKbdFlags::DISAMBIGUATE.union(KittyKbdFlags::REPORT_ALTERNATE_KEYS);

/// A press of the character key `s` under `flags`, reported with its
/// unshifted and base layout keys.
fn press_with_alternates(
    s: &str,
    mods: Modifiers,
    flags: KittyKbdFlags,
    unshifted: Option<char>,
    base_layout: Option<char>,
) -> Option<Vec<u8>> {
    super::encode(
        &lit(s),
        Some(s),
        mods,
        KeyEventKind::Press,
        flags,
        ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ false,
        /* win32_input_mode = */ false,
        KeyLocation::Standard,
        Alternates {
            unshifted,
            base_layout,
        },
    )
}

#[test]
fn disambiguate_reports_a_shifted_symbol_by_its_unshifted_key() {
    for (s, unshifted, mods, expected) in [
        ("#", '3', CTRL_SHIFT, "\x1b[51;6u"),
        (":", ';', CTRL_SHIFT, "\x1b[59;6u"),
        ("#", '3', Modifiers::SHIFT | Modifiers::ALT, "\x1b[51;4u"),
        ("{", '[', Modifiers::SHIFT | Modifiers::ALT, "\x1b[91;4u"),
        ("A", 'a', CTRL_SHIFT, "\x1b[97;6u"),
    ] {
        assert_eq!(
            press_with_alternates(s, mods, KittyKbdFlags::DISAMBIGUATE, Some(unshifted), None),
            Some(expected.as_bytes().to_vec()),
            "{s} with {mods:?}",
        );
    }
}

#[test]
fn alternate_keys_report_the_shifted_key_after_the_unshifted_one() {
    for (s, unshifted, expected) in [
        ("#", '3', "\x1b[51:35;6u"),
        (":", ';', "\x1b[59:58;6u"),
        ("+", '=', "\x1b[61:43;6u"),
        ("?", '/', "\x1b[47:63;6u"),
    ] {
        assert_eq!(
            press_with_alternates(
                s,
                CTRL_SHIFT,
                DISAMBIGUATE_ALTERNATES,
                Some(unshifted),
                None
            ),
            Some(expected.as_bytes().to_vec()),
            "{s}",
        );
    }
}

#[test]
fn alternate_keys_report_the_base_layout_key_after_an_empty_shifted_field() {
    for (s, mods, unshifted, base, expected) in [
        ("с", Modifiers::CTRL, None, 'c', "\x1b[1089::99;5u"),
        ("х", Modifiers::CTRL, None, '[', "\x1b[1093::91;5u"),
        ("С", CTRL_SHIFT, Some('с'), 'c', "\x1b[1089:1057:99;6u"),
        ("№", CTRL_SHIFT, Some('3'), '3', "\x1b[51:8470;6u"),
        ("c", Modifiers::CTRL, None, 'c', "\x1b[99;5u"),
    ] {
        assert_eq!(
            press_with_alternates(s, mods, DISAMBIGUATE_ALTERNATES, unshifted, Some(base)),
            Some(expected.as_bytes().to_vec()),
            "{s} with {mods:?}",
        );
    }
}

#[test]
fn the_base_layout_key_needs_the_alternate_keys_flag() {
    assert_eq!(
        press_with_alternates(
            "с",
            Modifiers::CTRL,
            KittyKbdFlags::DISAMBIGUATE,
            None,
            Some('c')
        ),
        Some(b"\x1b[1089;5u".to_vec()),
    );
}

#[test]
fn legacy_ctrl_shift_with_a_symbol_the_ctrl_table_lacks_is_csi_u_by_its_unshifted_key() {
    for (s, unshifted, expected) in [
        ("#", '3', b"\x1b[51;6u".as_slice()),
        (":", ';', b"\x1b[59;6u".as_slice()),
        ("+", '=', b"\x1b[61;6u".as_slice()),
    ] {
        assert_eq!(
            press_with_alternates(s, CTRL_SHIFT, KittyKbdFlags::empty(), Some(unshifted), None),
            Some(expected.to_vec()),
            "{s}",
        );
    }
}

/// `Ctrl+_` is readline's undo and `Ctrl+@` Emacs's set-mark; on a US
/// layout both need Shift, and the ctrl table maps the shifted symbol.
#[test]
fn legacy_ctrl_shift_with_a_symbol_the_ctrl_table_maps_keeps_its_c0_byte() {
    for (s, unshifted, expected) in [
        ("_", '-', 0x1f),
        ("?", '/', 0x7f),
        ("@", '2', 0x00),
        ("^", '6', 0x1e),
        ("~", '`', 0x1e),
    ] {
        assert_eq!(
            press_with_alternates(s, CTRL_SHIFT, KittyKbdFlags::empty(), Some(unshifted), None),
            Some(vec![expected]),
            "{s}",
        );
    }
}

#[test]
fn legacy_ctrl_or_alt_on_another_layout_uses_the_base_layout_key() {
    for (mods, expected) in [
        (Modifiers::CTRL, b"\x03".as_slice()),
        (Modifiers::ALT, b"\x1bc".as_slice()),
        (Modifiers::CTRL | Modifiers::ALT, b"\x1b\x03".as_slice()),
    ] {
        assert_eq!(
            press_with_alternates("с", mods, KittyKbdFlags::empty(), None, Some('c')),
            Some(expected.to_vec()),
            "{mods:?}",
        );
    }
}

#[test]
fn legacy_ctrl_shift_on_another_layout_keeps_the_typed_text() {
    assert_eq!(
        press_with_alternates(
            "С",
            CTRL_SHIFT,
            KittyKbdFlags::empty(),
            Some('с'),
            Some('c')
        ),
        Some("С".as_bytes().to_vec()),
    );
}

#[test]
fn a_release_reports_the_unshifted_key_code_without_alternates() {
    let flags = KittyKbdFlags::DISAMBIGUATE
        | KittyKbdFlags::REPORT_EVENT_TYPES
        | KittyKbdFlags::REPORT_ALTERNATE_KEYS;
    let release = super::encode(
        &lit("#"),
        None,
        CTRL_SHIFT,
        KeyEventKind::Release,
        flags,
        ModifyOtherKeys::Off,
        false,
        false,
        false,
        KeyLocation::Standard,
        Alternates {
            unshifted: Some('3'),
            base_layout: Some('3'),
        },
    );
    assert_eq!(release, Some(b"\x1b[51;6:3u".to_vec()));
}

const REPORT_ALL: KittyKbdFlags =
    KittyKbdFlags::DISAMBIGUATE.union(KittyKbdFlags::REPORT_ALL_AS_ESCAPES);
const REPORT_ALL_EVENTS: KittyKbdFlags = REPORT_ALL.union(KittyKbdFlags::REPORT_EVENT_TYPES);

/// `key` at `location` under `flags`, typing `text`.
fn at(
    key: &Key,
    text: Option<&str>,
    mods: Modifiers,
    kind: KeyEventKind,
    flags: KittyKbdFlags,
    location: KeyLocation,
) -> Option<Vec<u8>> {
    super::encode(
        key,
        text,
        mods,
        kind,
        flags,
        ModifyOtherKeys::Off,
        /* application_cursor = */ false,
        /* application_keypad = */ false,
        /* win32_input_mode = */ false,
        location,
        Alternates::default(),
    )
}

fn named(n: NamedKey) -> Key {
    Key::Named(n)
}

#[test]
fn functional_keys_take_their_private_use_codes_under_disambiguate() {
    for (key, expected) in [
        (NamedKey::PrintScreen, "\x1b[57361u"),
        (NamedKey::Pause, "\x1b[57362u"),
        (NamedKey::Menu, "\x1b[57363u"),
        (NamedKey::MediaPlay, "\x1b[57428u"),
        (NamedKey::MediaPause, "\x1b[57429u"),
        (NamedKey::MediaPlayPause, "\x1b[57430u"),
        (NamedKey::MediaStop, "\x1b[57432u"),
        (NamedKey::MediaFastForward, "\x1b[57433u"),
        (NamedKey::MediaRewind, "\x1b[57434u"),
        (NamedKey::MediaTrackNext, "\x1b[57435u"),
        (NamedKey::MediaTrackPrevious, "\x1b[57436u"),
        (NamedKey::MediaRecord, "\x1b[57437u"),
        (NamedKey::VolumeDown, "\x1b[57438u"),
        (NamedKey::VolumeUp, "\x1b[57439u"),
        (NamedKey::VolumeMute, "\x1b[57440u"),
        (NamedKey::Begin, "\x1b[E"),
    ] {
        assert_eq!(
            at(
                &named(key),
                None,
                Modifiers::empty(),
                KeyEventKind::Press,
                KittyKbdFlags::DISAMBIGUATE,
                KeyLocation::Standard,
            ),
            Some(expected.as_bytes().to_vec()),
            "{key:?}",
        );
    }
}

/// Kitty spec "Legacy functional keys": Menu is xterm's F16, and a key
/// without a legacy encoding is sent as `CSI u`.
#[test]
fn legacy_mode_sends_menu_as_csi_29_tilde_and_other_functional_keys_as_csi_u() {
    for (key, mods, expected) in [
        (NamedKey::Menu, Modifiers::empty(), "\x1b[29~"),
        (NamedKey::Menu, Modifiers::CTRL, "\x1b[29;5~"),
        (NamedKey::PrintScreen, Modifiers::empty(), "\x1b[57361u"),
        (NamedKey::VolumeMute, Modifiers::SHIFT, "\x1b[57440;2u"),
        (NamedKey::Begin, Modifiers::empty(), "\x1b[E"),
    ] {
        assert_eq!(
            encode_no_app_cursor(&named(key), None, mods, true, KittyKbdFlags::empty()),
            Some(expected.as_bytes().to_vec()),
            "{key:?} with {mods:?}",
        );
    }
}

#[test]
fn legacy_keypad_begin_is_ss3_under_decckm() {
    let bytes = encode(
        &named(NamedKey::Begin),
        None,
        Modifiers::empty(),
        true,
        KittyKbdFlags::empty(),
        ModifyOtherKeys::Off,
        /* application_cursor = */ true,
        false,
        false,
        KeyLocation::Numpad,
    );
    assert_eq!(bytes, Some(b"\x1bOE".to_vec()));
}

#[test]
fn modifier_and_lock_keys_are_reported_under_report_all_only() {
    for flags in [
        KittyKbdFlags::empty(),
        KittyKbdFlags::DISAMBIGUATE,
        KittyKbdFlags::DISAMBIGUATE | KittyKbdFlags::REPORT_EVENT_TYPES,
    ] {
        for key in [
            NamedKey::Shift,
            NamedKey::CapsLock,
            NamedKey::IsoLevel3Shift,
        ] {
            assert_eq!(
                at(
                    &named(key),
                    None,
                    Modifiers::empty(),
                    KeyEventKind::Press,
                    flags,
                    KeyLocation::Left,
                ),
                None,
                "{key:?} under {flags:?}",
            );
        }
    }
}

/// Kitty spec "Modifiers": a modifier key's press sets its own bit,
/// whichever side it is on.
#[test]
fn a_modifier_key_press_sets_its_own_bit() {
    for (key, location, expected) in [
        (NamedKey::Shift, KeyLocation::Left, "\x1b[57441;2u"),
        (NamedKey::Control, KeyLocation::Left, "\x1b[57442;5u"),
        (NamedKey::Alt, KeyLocation::Left, "\x1b[57443;3u"),
        (NamedKey::Super, KeyLocation::Left, "\x1b[57444;9u"),
        (NamedKey::Hyper, KeyLocation::Left, "\x1b[57445;17u"),
        (NamedKey::Meta, KeyLocation::Left, "\x1b[57446;33u"),
        (NamedKey::Shift, KeyLocation::Right, "\x1b[57447;2u"),
        (NamedKey::Control, KeyLocation::Right, "\x1b[57448;5u"),
        (NamedKey::Alt, KeyLocation::Right, "\x1b[57449;3u"),
        (NamedKey::Super, KeyLocation::Right, "\x1b[57450;9u"),
        (NamedKey::Hyper, KeyLocation::Right, "\x1b[57451;17u"),
        (NamedKey::Meta, KeyLocation::Right, "\x1b[57452;33u"),
        (NamedKey::IsoLevel3Shift, KeyLocation::Right, "\x1b[57453u"),
        (
            NamedKey::IsoLevel5Shift,
            KeyLocation::Standard,
            "\x1b[57454u",
        ),
        (NamedKey::CapsLock, KeyLocation::Standard, "\x1b[57358u"),
        (NamedKey::ScrollLock, KeyLocation::Standard, "\x1b[57359u"),
        (NamedKey::NumLock, KeyLocation::Numpad, "\x1b[57360u"),
    ] {
        assert_eq!(
            at(
                &named(key),
                None,
                Modifiers::empty(),
                KeyEventKind::Press,
                REPORT_ALL,
                location,
            ),
            Some(expected.as_bytes().to_vec()),
            "{key:?} at {location:?}",
        );
    }
}

/// The release reports the bits the front-end sends: Ctrl stays set
/// while the other Control key is held, and Hyper, which the front-end
/// cannot report, is clear.
#[test]
fn a_modifier_key_release_keeps_the_reported_bits() {
    let release = |key, mods, location| {
        at(
            &named(key),
            None,
            mods,
            KeyEventKind::Release,
            REPORT_ALL_EVENTS,
            location,
        )
    };
    assert_eq!(
        release(NamedKey::Control, Modifiers::CTRL, KeyLocation::Left),
        Some(b"\x1b[57442;5:3u".to_vec())
    );
    assert_eq!(
        release(NamedKey::Control, Modifiers::empty(), KeyLocation::Right),
        Some(b"\x1b[57448;1:3u".to_vec())
    );
    assert_eq!(
        release(NamedKey::Hyper, Modifiers::empty(), KeyLocation::Left),
        Some(b"\x1b[57445;1:3u".to_vec())
    );
}

#[test]
fn keypad_keys_without_text_take_their_own_codes_under_disambiguate() {
    for (key, text, expected) in [
        (named(NamedKey::End), None, "\x1b[57424u"),
        (named(NamedKey::ArrowDown), None, "\x1b[57420u"),
        (named(NamedKey::PageDown), None, "\x1b[57422u"),
        (named(NamedKey::ArrowLeft), None, "\x1b[57417u"),
        (named(NamedKey::ArrowRight), None, "\x1b[57418u"),
        (named(NamedKey::Home), None, "\x1b[57423u"),
        (named(NamedKey::ArrowUp), None, "\x1b[57419u"),
        (named(NamedKey::PageUp), None, "\x1b[57421u"),
        (named(NamedKey::Insert), None, "\x1b[57425u"),
        (named(NamedKey::Delete), None, "\x1b[57426u"),
        (named(NamedKey::Enter), Some("\r"), "\x1b[57414u"),
        (named(NamedKey::Begin), None, "\x1b[E"),
    ] {
        assert_eq!(
            at(
                &key,
                text,
                Modifiers::empty(),
                KeyEventKind::Press,
                KittyKbdFlags::DISAMBIGUATE,
                KeyLocation::Numpad,
            ),
            Some(expected.as_bytes().to_vec()),
            "{key:?}",
        );
    }
}

#[test]
fn a_keypad_key_typing_text_sends_it_under_disambiguate_unless_ctrl_escapes_it() {
    let kp = |mods| {
        at(
            &lit("1"),
            Some("1"),
            mods,
            KeyEventKind::Press,
            KittyKbdFlags::DISAMBIGUATE,
            KeyLocation::Numpad,
        )
    };
    assert_eq!(kp(Modifiers::empty()), Some(b"1".to_vec()));
    assert_eq!(kp(Modifiers::CTRL), Some(b"\x1b[57400;5u".to_vec()));
}

#[test]
fn report_all_escapes_every_keypad_key_by_its_own_code() {
    for (s, expected) in [
        ("0", "\x1b[57399u"),
        ("9", "\x1b[57408u"),
        (".", "\x1b[57409u"),
        ("/", "\x1b[57410u"),
        ("*", "\x1b[57411u"),
        ("-", "\x1b[57412u"),
        ("+", "\x1b[57413u"),
        ("=", "\x1b[57415u"),
        (",", "\x1b[57416u"),
    ] {
        assert_eq!(
            at(
                &lit(s),
                Some(s),
                Modifiers::empty(),
                KeyEventKind::Press,
                REPORT_ALL,
                KeyLocation::Numpad,
            ),
            Some(expected.as_bytes().to_vec()),
            "{s}",
        );
    }
}

/// Kitty spec "Legacy functional keys": "All keypad keys are reported as
/// their equivalent non-keypad keys."
#[test]
fn legacy_keypad_keys_are_their_non_keypad_keys() {
    for (key, text, expected) in [
        (named(NamedKey::End), None, b"\x1b[F".as_slice()),
        (named(NamedKey::Enter), Some("\r"), b"\r".as_slice()),
        (lit("1"), Some("1"), b"1".as_slice()),
    ] {
        assert_eq!(
            at(
                &key,
                text,
                Modifiers::empty(),
                KeyEventKind::Press,
                KittyKbdFlags::empty(),
                KeyLocation::Numpad,
            ),
            Some(expected.to_vec()),
            "{key:?}",
        );
    }
}
