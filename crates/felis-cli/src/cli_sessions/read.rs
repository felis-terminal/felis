use anyhow::Result;
use felis_client_core::Connection;
use felis_client_core::json::{rfc3339_utc, roster_short_id};
use felis_client_core::protocol::AttachCarrier;
use felis_client_core::protocol::{
    ByteSpan, ColSpan, RegionSource, SearchOptions, SearchSource, SearchToClientMsg, SessionHex,
};
use felis_client_core::sessions::{self, CaptureOptions, CapturedRow, Resolved};
use tokio::io::{AsyncRead, AsyncWrite};

use super::{checked_roster, session_failure};
use crate::cli_output::{
    CaptureRow, Format, ListResult, Reporter, SearchMatch, SessionObject, stdoutln,
};

/// "No daemon" (exit 2) and "0 sessions" (exit 0) are distinct
/// (docs/reference/ipc.md "CLI clients").
pub(super) async fn cmd_list<R, W>(
    mut conn: Connection<R, W>,
    out: &Reporter,
    tag_filter: &[String],
) -> Result<i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let sessions = match checked_roster(&mut conn, out).await {
        Ok(s) => s,
        Err(code) => return Ok(code),
    };
    let filtered = || {
        sessions
            .iter()
            .filter(|s| sessions::has_any_tag(s, tag_filter))
    };
    if out.machine() {
        // `short_id` is shortened against the whole roster, not the
        // filtered view: a prefix unique only within a `--tag` filter
        // would stop resolving as soon as the filter changed.
        out.result(&ListResult {
            sessions: filtered()
                .map(|s| SessionObject::in_roster(s, &sessions))
                .collect(),
        });
    } else {
        // A `--tag` filter that excludes everything prints nothing.
        let mut any = false;
        for s in filtered() {
            any = true;
            out.line(crate::format_session_line(
                s,
                &roster_short_id(s.id, &sessions),
            ));
        }
        if !any && tag_filter.is_empty() {
            out.line("no sessions");
        }
    }
    Ok(0)
}

pub(super) async fn cmd_info<R, W>(
    mut conn: Connection<R, W>,
    out: &Reporter,
    id: &str,
) -> Result<i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let Resolved { session, short_id } = match sessions::resolve(&mut conn, id).await {
        Ok(resolved) => resolved,
        Err(err) => return Ok(session_failure(out, "info", &err)),
    };
    let session = &session;
    if out.machine() {
        out.result(&SessionObject::from_info(session, short_id));
    } else {
        // No column alignment: free-form title/cwd would push the value
        // column past any sane width. `id:` first so `head -1` yields
        // the hex id.
        stdoutln!("id:       {}", SessionHex(session.id));
        stdoutln!("short:    {short_id}");
        stdoutln!("size:     {}x{}", session.dims.rows, session.dims.cols);
        if let Some(secs) = session.idle_seconds {
            stdoutln!("idle:     {}", crate::format_idle_age(secs));
        }
        if session.exited {
            stdoutln!("exited:   yes (in post-exit grace)");
        }
        if let Some(title) = session.title.as_deref().filter(|t| !t.trim().is_empty()) {
            stdoutln!("title:    {}", title.trim());
        }
        if let Some(cwd) = session.cwd.as_deref().filter(|c| !c.trim().is_empty()) {
            stdoutln!("cwd:      {}", cwd.trim());
        }
        if let Some(dir) = session.spawn_cwd.as_deref() {
            stdoutln!("spawned:  {dir}");
        }
        if let Some(fg) = session
            .foreground
            .as_deref()
            .filter(|f| !f.trim().is_empty())
        {
            stdoutln!("running:  {}", fg.trim());
        }
        if !session.tags.is_empty() {
            stdoutln!("tags:     {}", session.tags.join(" "));
        }
        if let Some(code) = session.last_exit_code {
            stdoutln!("exit:     {code}");
        }
        for record in &session.program_status {
            stdoutln!("status:   {}", status_line(record));
        }
        if let Some(progress) = &session.terminal_progress {
            stdoutln!("progress: {}", progress_line(progress));
        }
        for attachment in &session.attachments {
            let carrier = match attachment.carrier {
                Some(AttachCarrier::Local {
                    client_pid: Some(pid),
                }) => format!(", local, pid {pid}"),
                Some(AttachCarrier::Local { client_pid: None }) => ", local".to_owned(),
                Some(AttachCarrier::Relay { .. }) => ", relay".to_owned(),
                None => String::new(),
            };
            stdoutln!(
                "window:   {} (attached {}{carrier}){}",
                attachment.id,
                rfc3339_utc(attachment.attached_at),
                if attachment.input_owner {
                    " [input owner]"
                } else {
                    ""
                },
            );
        }
        if let Some(n) = &session.last_notification {
            let text = if n.notification.body.trim().is_empty() {
                n.notification.title.as_deref().unwrap_or("").trim()
            } else {
                n.notification.body.trim()
            };
            stdoutln!(
                "notify:   [{}] {} ({} ago)",
                n.notification.urgency.as_str(),
                text,
                crate::format_idle_age(n.age_seconds),
            );
        }
    }
    Ok(0)
}

/// The wire always carries plain `text`; `--ansi` asks the daemon to
/// send each row's SGR reconstruction beside it, so every pairing is
/// serviceable for every source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowEncoding {
    Text,
    /// SGR-reconstructed rows standing in for the text (plain
    /// `--ansi`, meant for a pager).
    Ansi,
    Both,
}

impl RowEncoding {
    pub(super) const fn resolve(ansi: bool, format: Format) -> Self {
        match (ansi, format.is_machine()) {
            (false, _) => Self::Text,
            (true, false) => Self::Ansi,
            (true, true) => Self::Both,
        }
    }

    pub(super) fn wants_ansi(self) -> bool {
        self != Self::Text
    }
}

/// The daemon indexes rows in the region's own coordinate space
/// (scrollback negative, live grid `0..rows`, mark ranges from 0) and
/// applies the `--lines` tail before anything crosses the wire.
pub(super) async fn cmd_capture<R, W>(
    mut conn: Connection<R, W>,
    out: &Reporter,
    id_prefix: &str,
    encoding: RowEncoding,
    source: RegionSource,
    lines: Option<u32>,
) -> Result<i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let options = CaptureOptions {
        source,
        ansi: encoding.wants_ansi(),
        max_rows: lines,
    };
    let capture = match sessions::capture(&mut conn, id_prefix, options).await {
        Ok(capture) => capture,
        Err(err) => return Ok(session_failure(out, "capture", &err)),
    };
    print_capture(out, &capture.rows, encoding);
    // The rows already emitted stand; the failing terminal says the
    // capture is not complete.
    if let Some(failure) = capture.failed {
        return Ok(session_failure(out, "capture", &failure.into()));
    }
    out.end(
        u64::try_from(capture.rows.len()).unwrap_or(u64::MAX),
        capture.exit_code,
    );
    Ok(0)
}

/// Text mode stitches soft-wrapped rows into logical lines. Machine framing
/// keeps one object per row so daemon-assigned indices stay meaningful,
/// carrying `soft_wrap_continued` so consumers can stitch if desired.
fn print_capture(out: &Reporter, rows: &[CapturedRow], encoding: RowEncoding) {
    if out.machine() {
        for r in rows {
            out.item(&CaptureRow {
                row: i64::from(r.row),
                text: &r.text,
                ansi: match encoding {
                    RowEncoding::Both => r.ansi.as_deref(),
                    RowEncoding::Text | RowEncoding::Ansi => None,
                },
                soft_wrap_continued: r.soft_wrap_continued,
            });
        }
        return;
    }

    let texts: Vec<&str> = rows
        .iter()
        .map(|r| match encoding {
            RowEncoding::Ansi => r.ansi.as_deref().unwrap_or(&r.text),
            RowEncoding::Text | RowEncoding::Both => r.text.as_str(),
        })
        .collect();
    let continued: Vec<bool> = rows.iter().map(|r| r.soft_wrap_continued).collect();
    for line in felis_client_core::grid::logical_lines(&texts, &continued) {
        let line = line.concat();
        stdoutln!("{line}");
    }
}

/// Exit 0 with at least one match, 1 for none or session not found, 2
/// daemon-unreachable / protocol error.
pub(super) async fn cmd_search<R, W>(
    mut conn: Connection<R, W>,
    out: &Reporter,
    id_prefix: &str,
    pattern: &str,
    options: SearchOptions,
    source: SearchSource,
) -> Result<i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let opened = sessions::search(&mut conn, id_prefix, pattern.to_owned(), options, source).await;
    let mut search = match opened {
        Ok(search) => search,
        Err(err) => return Ok(session_failure(out, "search", &err)),
    };
    let mut total: u32 = 0;
    loop {
        match search.next().await {
            Ok(Some(SearchToClientMsg::Match {
                line_index,
                text,
                byte_spans,
                col_spans,
                ..
            })) => {
                total = total.saturating_add(1);
                print_search_match(out, line_index, &text, &byte_spans, &col_spans);
            }
            Ok(None) => break,
            Err(err) => return Ok(session_failure(out, "search", &err)),
        }
    }
    out.end(u64::from(search.count().unwrap_or(total)), None);
    Ok(i32::from(total == 0))
}

fn print_search_match(
    out: &Reporter,
    line_index: i64,
    text: &str,
    byte_spans: &[ByteSpan],
    col_spans: &[ColSpan],
) {
    if out.machine() {
        out.item(&search_match(line_index, text, byte_spans, col_spans));
    } else {
        // grep-style `<line>:<text>`; `line_index` anchors a stitched
        // soft-wrapped line at its topmost row.
        stdoutln!("{line_index}:{text}");
    }
}

/// `col_spans` are per-row highlight segments
/// `[row_line_index, col_start, col_end]`; a match crossing a soft-wrap
/// edge emits one per touched row.
fn search_match<'a>(
    line_index: i64,
    text: &'a str,
    byte_spans: &[ByteSpan],
    col_spans: &[ColSpan],
) -> SearchMatch<'a> {
    SearchMatch {
        line_index,
        text,
        byte_spans: byte_spans.iter().map(|s| [s.start, s.end]).collect(),
        col_spans: col_spans
            .iter()
            .map(|c| [c.line_index, i64::from(c.col_start), i64::from(c.col_end)])
            .collect(),
    }
}

/// One record on one line: `<id> <state>[ <kind>][ <progress>%][ [<app>]][ <title>][: <msg>]`,
/// the root record shown as `(root)`. Producer text is printed with its
/// direction controls spelled out: this line lands outside any grid
/// that would mark them.
fn status_line(record: &felis_client_core::protocol::ProgramStatusRecord) -> String {
    use std::fmt::Write as _;

    let mut line = if record.id.is_empty() {
        "(root)".to_owned()
    } else {
        disarm(&record.id)
    };
    let _ = write!(line, " {}", disarm(&record.state));
    if let Some(kind) = &record.kind {
        let _ = write!(line, " {}", disarm(kind));
    }
    if let Some(progress) = record.progress {
        let _ = write!(line, " {progress}%");
    }
    if let Some(app) = &record.app {
        let _ = write!(line, " [{}]", disarm(app));
    }
    if let Some(title) = &record.title {
        let _ = write!(line, " {}", disarm(title));
    }
    if let Some(msg) = &record.msg {
        let _ = write!(line, ": {}", disarm(msg));
    }
    line
}

/// `<state>[ <value>%]`.
fn progress_line(progress: &felis_client_core::protocol::TerminalProgress) -> String {
    let state = disarm(&progress.state);
    match progress.value {
        Some(value) => format!("{state} {value}%"),
        None => state,
    }
}

/// Spells each UAX #9 explicit-formatting character and the implicit
/// direction marks (LRM, RLM, ALM) as `<U+XXXX>`, and every other
/// control character the same way.
fn disarm(text: &str) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if felis_client_core::grid::bidi::is_override(c)
            || matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}')
            || c.is_control()
        {
            let _ = write!(out, "<U+{:04X}>", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod status_line_tests {
    use felis_client_core::protocol::ProgramStatusRecord;

    use super::{progress_line, status_line};

    fn record(id: &str, state: &str) -> ProgramStatusRecord {
        ProgramStatusRecord {
            id: id.into(),
            state: state.into(),
            kind: None,
            progress: None,
            app: None,
            title: None,
            msg: None,
        }
    }

    #[test]
    fn a_progress_prints_its_state_and_any_value() {
        use felis_client_core::protocol::TerminalProgress;
        let progress = |state: &str, value| TerminalProgress {
            state: state.into(),
            value,
        };
        assert_eq!(progress_line(&progress("error", Some(71))), "error 71%");
        assert_eq!(
            progress_line(&progress("indeterminate", None)),
            "indeterminate"
        );
    }

    #[test]
    fn a_bare_root_record_prints_its_state() {
        assert_eq!(status_line(&record("", "idle")), "(root) idle");
    }

    #[test]
    fn every_key_prints_in_order() {
        let line = status_line(&ProgramStatusRecord {
            kind: Some("permission".into()),
            progress: Some(40),
            app: Some("cargo".into()),
            title: Some("tests".into()),
            msg: Some("allow network?".into()),
            ..record("build/test", "blocked")
        });
        assert_eq!(
            line,
            "build/test blocked permission 40% [cargo] tests: allow network?"
        );
    }

    #[test]
    fn direction_controls_in_producer_text_are_spelled_out() {
        let line = status_line(&ProgramStatusRecord {
            title: Some("a\u{202E}b\u{2066}c".into()),
            msg: Some("\u{200F}x\u{061C}".into()),
            ..record("", "done")
        });
        assert_eq!(line, "(root) done a<U+202E>b<U+2066>c: <U+200F>x<U+061C>");
    }

    #[test]
    fn right_to_left_script_is_content_and_printed_as_is() {
        let line = status_line(&ProgramStatusRecord {
            msg: Some("\u{05E9}\u{05DC}\u{05D5}\u{05DD}".into()),
            ..record("", "done")
        });
        assert_eq!(line, "(root) done: \u{05E9}\u{05DC}\u{05D5}\u{05DD}");
    }
}
