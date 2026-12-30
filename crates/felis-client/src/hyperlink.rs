//! The pointer's icon and the platform launcher an OSC 8 link opens through.

#![allow(unreachable_pub)]

#[cfg(not(target_os = "windows"))]
use std::process::{Command, Stdio};

use felis_client_core::{ActivationTarget, ShadowScreen};
use winit::window::CursorIcon;

/// `Pointer` while an activation is armed (the Ctrl+Click affordance),
/// overriding any program request; otherwise the program's `OSC 22` shape
/// applies (`None` ⇒ the default arrow), so program-side mouse reporting
/// (vim's `set mouse=a`, lazygit) keeps the arrow.
#[must_use]
pub fn pointer_icon(shadow: &ShadowScreen, activation_armed: bool) -> CursorIcon {
    if activation_armed {
        return CursorIcon::Pointer;
    }
    shadow
        .pointer_shape()
        .map_or(CursorIcon::Default, css_cursor_to_icon)
}

/// The `OSC 22` payload is a CSS `cursor` keyword; an unknown-but-valid
/// keyword falls back to the default arrow rather than erroring, matching
/// every other terminal.
#[must_use]
fn css_cursor_to_icon(name: &str) -> CursorIcon {
    match name {
        "context-menu" => CursorIcon::ContextMenu,
        "help" => CursorIcon::Help,
        "pointer" => CursorIcon::Pointer,
        "progress" => CursorIcon::Progress,
        "wait" => CursorIcon::Wait,
        "cell" => CursorIcon::Cell,
        "crosshair" => CursorIcon::Crosshair,
        "text" => CursorIcon::Text,
        "vertical-text" => CursorIcon::VerticalText,
        "alias" => CursorIcon::Alias,
        "copy" => CursorIcon::Copy,
        "move" => CursorIcon::Move,
        "no-drop" => CursorIcon::NoDrop,
        "not-allowed" => CursorIcon::NotAllowed,
        "grab" => CursorIcon::Grab,
        "grabbing" => CursorIcon::Grabbing,
        "e-resize" => CursorIcon::EResize,
        "n-resize" => CursorIcon::NResize,
        "ne-resize" => CursorIcon::NeResize,
        "nw-resize" => CursorIcon::NwResize,
        "s-resize" => CursorIcon::SResize,
        "se-resize" => CursorIcon::SeResize,
        "sw-resize" => CursorIcon::SwResize,
        "w-resize" => CursorIcon::WResize,
        "ew-resize" => CursorIcon::EwResize,
        "ns-resize" => CursorIcon::NsResize,
        "nesw-resize" => CursorIcon::NeswResize,
        "nwse-resize" => CursorIcon::NwseResize,
        "col-resize" => CursorIcon::ColResize,
        "row-resize" => CursorIcon::RowResize,
        "all-scroll" => CursorIcon::AllScroll,
        "zoom-in" => CursorIcon::ZoomIn,
        "zoom-out" => CursorIcon::ZoomOut,
        // "default", "none" (no cell-model equivalent), and unknown keywords.
        _ => CursorIcon::Default,
    }
}

/// The argv shape the launcher hands to `Command`: a program name plus
/// the target as one whole argument, never a shell command line. Factored
/// out of `open_url` so the boundary is assertable in a unit test the way
/// `ShellExecuteArgs` pins the Windows shape below.
#[cfg(not(target_os = "windows"))]
fn launch_argv(target: &ActivationTarget) -> (&'static str, &str) {
    #[cfg(target_os = "linux")]
    let program = "xdg-open";
    #[cfg(target_os = "macos")]
    let program = "open";
    (program, target.as_str())
}

/// Launches URLs via `xdg-open` (Linux) or `open` (macOS).
///
/// Waits on the spawned child in a background thread to reap zombies without
/// blocking the UI thread during browser startup.
#[cfg(not(target_os = "windows"))]
pub fn open_url(target: &ActivationTarget) -> std::io::Result<()> {
    let (program, arg) = launch_argv(target);
    let mut child = Command::new(program)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    drop(std::thread::spawn(move || {
        drop(child.wait());
    }));
    Ok(())
}

/// Passes URLs to Windows `ShellExecuteW` as an inert wide string.
///
/// Uses `ShellExecuteW` rather than `cmd /c start` to prevent shell injection via URI meta-characters.
/// Runs on a background thread to avoid blocking on registry resolution or handler cold starts.
#[cfg(target_os = "windows")]
pub fn open_url(target: &ActivationTarget) -> std::io::Result<()> {
    let args = ShellExecuteArgs::for_url(target)?;
    drop(std::thread::spawn(move || {
        if let Err(err) = args.execute() {
            tracing::warn!(?err, "the Windows shell declined the URL");
        }
    }));
    Ok(())
}

/// A value rather than three expressions at the call site so the hand-off
/// shape (URL as one whole argument, no command line) is assertable on
/// the hosts felis's CI has.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug)]
struct ShellExecuteArgs {
    /// `lpOperation`.
    verb: Vec<u16>,
    /// `lpFile`: the entire URL.
    file: Vec<u16>,
    /// `lpParameters`. Always `None`; modeled so its absence is assertable.
    parameters: Option<Vec<u16>>,
}

#[cfg(any(target_os = "windows", test))]
impl ShellExecuteArgs {
    fn for_url(target: &ActivationTarget) -> std::io::Result<Self> {
        Ok(Self {
            // The explicit "open" verb: a handler whose registered default
            // verb is "edit" or "print" would otherwise do that to the URL.
            verb: wide_z("open")?,
            // `wide_z`'s NUL check stays as defense in depth even though
            // `ActivationTarget::parse` already refuses one: this call
            // must stay safe against any future caller that skips parse.
            file: wide_z(target.as_str())?,
            parameters: None,
        })
    }
}

#[cfg(target_os = "windows")]
impl ShellExecuteArgs {
    /// Run the hand-off. Blocking, so it belongs off the UI thread.
    fn execute(&self) -> std::io::Result<()> {
        use windows_sys::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        };

        // Handlers may require an initialized COM apartment on this thread.
        // Initializing here leaves winit as sole owner of the UI thread apartment.
        // Only non-negative codes take a reference that requires uninitializing.

        // SAFETY: both are documented per-thread COM lifecycle calls
        // with no pointer arguments; null is the documented value for
        // the reserved one.
        #[allow(unsafe_code)] // against the workspace `unsafe_code = "deny"`.
        let com = unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        // SAFETY: `ShellExecuteW` reads the NUL-terminated UTF-16
        // buffers for the duration of the call and retains none; all
        // outlive it in `self`. The null `hwnd` / `lpdirectory`
        // arguments are the documented "no owner window" and "inherit
        // the current directory" cases, and a null `lpparameters` is
        // "no command line".
        #[allow(unsafe_code)] // against the workspace `unsafe_code = "deny"`.
        let rc = unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                std::ptr::null_mut(),
                self.verb.as_ptr(),
                self.file.as_ptr(),
                self.parameters
                    .as_ref()
                    .map_or(std::ptr::null(), Vec::as_ptr),
                std::ptr::null(),
                windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
            )
        };
        if com >= 0 {
            // SAFETY: balances the `CoInitializeEx` above, on the same
            // thread, and only when that call took a reference.
            #[allow(unsafe_code)] // against the workspace `unsafe_code = "deny"`.
            unsafe {
                CoUninitialize();
            }
        }
        // The documented success test is "greater than 32"; at or below it
        // the returned value is the error code and `GetLastError` is not
        // set, so `last_os_error` would report an unrelated errno.
        if rc.addr() > 32 {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "ShellExecuteW declined the URL (code {})",
                rc.addr()
            )))
        }
    }
}

/// An interior NUL is rejected rather than truncating: the URI would
/// otherwise reach the shell as its own prefix.
///
/// Compiled off Windows as well so the metacharacter suite runs on the CI
/// that exists.
#[cfg(any(target_os = "windows", test))]
fn wide_z(url: &str) -> std::io::Result<Vec<u16>> {
    if url.contains('\0') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "URL contains an interior NUL",
        ));
    }
    Ok(url.encode_utf16().chain(std::iter::once(0)).collect())
}

#[cfg(test)]
mod tests {
    use felis_client_core::grid::{Cell, RowEncode, StyleTable, encode_row};
    use felis_client_core::hyperlink::{LinkContext, LinkGesture};
    use felis_client_core::protocol::{GridMsg, RowPayload};
    use felis_client_core::{ActivationRejection, GridPos, Modifiers};

    use super::*;

    #[test]
    fn every_shape_the_daemon_reports_as_supported_has_its_own_icon() {
        for name in felis_grid::POINTER_SHAPE_NAMES {
            assert_eq!(
                css_cursor_to_icon(name) == CursorIcon::Default,
                *name == "default",
                "{name}"
            );
        }
    }

    fn screen_asking_for(shape: Option<&str>) -> ShadowScreen {
        let mut shadow = ShadowScreen::new(1, 5);
        shadow
            .apply(&GridMsg::PointerShape {
                name: shape.map(str::to_owned),
            })
            .unwrap();
        shadow
    }

    #[test]
    fn the_program_osc_22_shape_applies_while_no_link_is_armed() {
        assert_eq!(
            pointer_icon(&screen_asking_for(Some("text")), false),
            CursorIcon::Text
        );
    }

    #[test]
    fn an_armed_link_overrides_the_program_shape() {
        assert_eq!(
            pointer_icon(&screen_asking_for(Some("text")), true),
            CursorIcon::Pointer
        );
    }

    #[test]
    fn osc_22_reset_returns_to_default_arrow() {
        let mut shadow = screen_asking_for(Some("wait"));
        shadow.apply(&GridMsg::PointerShape { name: None }).unwrap();
        assert_eq!(pointer_icon(&shadow, false), CursorIcon::Default);
    }

    #[test]
    fn the_pointer_icon_promises_a_click_only_on_a_link_that_would_open() {
        for (uri, icon) in [
            ("https://example.com", CursorIcon::Pointer),
            ("https://example.com/\u{202e}gpj.exe", CursorIcon::Default),
        ] {
            let mut shadow = ShadowScreen::new(1, 1);
            shadow
                .apply(&GridMsg::Hyperlink {
                    id: 1,
                    anchor: None,
                    uri: uri.to_owned(),
                })
                .unwrap();
            let cell = Cell {
                link: std::num::NonZeroU16::new(1),
                ..Cell::default()
            };
            let row = encode_row(
                RowEncode {
                    cells: &[cell],
                    pad_to: 1,
                    sized_cells: &[],
                    soft_wrap_continued: false,
                },
                &StyleTable::new(),
            )
            .unwrap();
            shadow
                .apply(&GridMsg::RowDelta {
                    rows: vec![(0, RowPayload(row))],
                })
                .unwrap();
            let mut links = LinkGesture::default();
            links.hover(LinkContext {
                shadow: &shadow,
                cell: Some(GridPos { row: 0, col: 0 }),
                mods: Modifiers::CONTROL,
                preview_row_free: true,
            });
            assert_eq!(pointer_icon(&shadow, links.is_armed()), icon, "{uri}");
        }
    }

    #[test]
    fn css_cursor_to_icon_maps_known_and_falls_back_for_unknown() {
        assert_eq!(css_cursor_to_icon("crosshair"), CursorIcon::Crosshair);
        assert_eq!(css_cursor_to_icon("ew-resize"), CursorIcon::EwResize);
        assert_eq!(css_cursor_to_icon("not-allowed"), CursorIcon::NotAllowed);
        // "none" has no cell-model equivalent.
        assert_eq!(css_cursor_to_icon("none"), CursorIcon::Default);
        assert_eq!(css_cursor_to_icon("made-up"), CursorIcon::Default);
    }

    /// Asserts the terminator is present and is the only NUL.
    fn from_wide_z(buf: &[u16]) -> String {
        let (last, body) = buf.split_last().expect("buffer is never empty");
        assert_eq!(*last, 0, "buffer must be NUL-terminated");
        assert!(!body.contains(&0), "the terminator must be the only NUL");
        String::from_utf16(body).expect("round-trips through UTF-16")
    }

    /// Every character cmd.exe treats as syntax; all printable by a remote
    /// program inside an OSC 8 URI.
    const HOSTILE_URLS: &[&str] = &[
        "https://example.com/?a=1&b=2&calc.exe",
        "https://example.com/x|calc.exe",
        "https://example.com/x<in.txt",
        "https://example.com/x>out.txt",
        "https://example.com/x^&calc.exe",
        "https://example.com/x%COMSPEC%",
        r#"https://example.com/" & calc.exe & ""#,
        "https://example.com/a\nb",
    ];

    #[test]
    fn the_windows_handoff_carries_a_hostile_url_as_one_inert_file_argument() {
        // Pins that the URL becomes the whole `lpFile` and carries no command line
        // for cmd.exe to parse, preventing command injection.
        for url in HOSTILE_URLS {
            let Ok(target) = ActivationTarget::parse(url) else {
                // The one entry with a literal newline is a control
                // character: the activation boundary refuses it outright,
                // so it never reaches this hand-off to pin.
                assert_eq!(*url, "https://example.com/a\nb");
                continue;
            };
            let args = ShellExecuteArgs::for_url(&target).expect("a NUL-free URL encodes");
            assert_eq!(
                from_wide_z(&args.file),
                *url,
                "the URL must be lpFile, verbatim: no escaping, splitting, or dropping"
            );
            assert_eq!(
                from_wide_z(&args.verb),
                "open",
                "the operation must be the `open` verb, never a program to run"
            );
            assert!(
                args.parameters.is_none(),
                "a command line beside the URL is the shape that was removed"
            );
        }
    }

    #[test]
    fn the_newline_hostile_url_is_stopped_at_the_activation_boundary() {
        // The activation-time control-char check (`ActivationRejection`)
        // closes this vector before any launcher sees it, which is why
        // the hand-off test above skips it rather than pinning it.
        assert_eq!(
            ActivationTarget::parse("https://example.com/a\nb"),
            Err(ActivationRejection::ControlChar)
        );
    }

    #[test]
    fn wide_z_rejects_an_interior_nul() {
        // Defense in depth: `ActivationTarget::parse` already refuses a
        // NUL before `ShellExecuteArgs` ever sees one, but truncating at
        // the NUL here would still send the shell a different destination
        // than the cell the user clicked, so the low-level guard stays.
        let err = wide_z("https://example.com/\0evil").expect_err("interior NUL is rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn the_windows_handoff_encodes_non_ascii_as_utf16() {
        // Surrogate pairs are two code units; a one-unit-per-char encoding
        // would corrupt an IDN or emoji URL.
        let target = ActivationTarget::parse("https://例え.jp/🐈").expect("non-ASCII URL parses");
        let args = ShellExecuteArgs::for_url(&target).expect("non-ASCII URL encodes");
        assert_eq!(from_wide_z(&args.file), "https://例え.jp/🐈");
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn launch_argv_passes_the_target_as_one_verbatim_argument_to_the_platform_opener() {
        // Pins the Unix boundary the way `ShellExecuteArgs` pins Windows:
        // the target is the whole, single argument, never assembled into
        // a shell command line.
        let mut pinned = 0;
        for url in HOSTILE_URLS {
            let Ok(target) = ActivationTarget::parse(url) else {
                // Pinned rather than skipped silently: refusing `%` or `&`
                // in `ActivationTarget::parse` would otherwise empty this loop
                // and leave the test green while asserting nothing. The newline
                // entry is stopped upstream; see
                // `the_newline_hostile_url_is_stopped_at_the_activation_boundary`.
                assert_eq!(*url, "https://example.com/a\nb");
                continue;
            };
            let (program, arg) = launch_argv(&target);
            #[cfg(target_os = "linux")]
            assert_eq!(program, "xdg-open");
            #[cfg(target_os = "macos")]
            assert_eq!(program, "open");
            assert_eq!(arg, *url, "the target must be the whole argument, verbatim");
            pinned += 1;
        }
        assert_eq!(pinned, HOSTILE_URLS.len() - 1);
    }
}
