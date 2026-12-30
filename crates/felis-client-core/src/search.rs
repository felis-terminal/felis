//! The scrollback search a window runs: the query being typed, the hits
//! the daemon streams back, and the walk between them.

use felis_protocol::messages::{
    ColSpan, Key, KeyEvent, KeyEventKind, NamedKey, SearchOptions, SearchSource, SearchToClientMsg,
    SearchToDaemonMsg, ViewportAnchor,
};

use crate::protocol::StreamId;
use crate::shadow::ShadowScreen;
use crate::viewport::{ViewportPosition, composed_row_for_line, viewport_for_hit};

/// What to do on the connection, in field order.
#[must_use]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SearchOutput {
    /// Otherwise the daemon keeps walking a scrollback nobody is watching.
    pub cancel: Option<StreamId>,
    /// To open as a stream, whose id goes to [`Search::opened`], or whose
    /// refusal goes to [`Search::refused`].
    pub open: Option<SearchToDaemonMsg>,
    pub view: Option<ViewportPosition>,
}

/// A highlighted run of cells on one row of the shown screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleHit {
    pub row: u16,
    pub col_start: u16,
    /// Exclusive.
    pub col_end: u16,
    pub is_current: bool,
}

/// One connection's search: a stream id means nothing on the next, so a
/// new connection starts from the default, which is closed.
#[derive(Debug, Default)]
pub struct Search {
    mode: Mode,
    query: String,
    /// Daemon emission order is newest-first (`line_index` closer to `-1`
    /// ahead of older scrollback), so `matches[0]` is the youngest hit.
    matches: Vec<Hit>,
    /// `None` until the walk starts, which the stream's clean end does by
    /// itself.
    current: Option<usize>,
    /// The daemon's refusal, or this side's.
    error: Option<String>,
    /// `Some` while the daemon is still searching.
    stream: Option<StreamId>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Mode {
    #[default]
    Off,
    Composing,
    Active,
}

/// `matches` is newest-first, so `Older` advances the index and `Newer`
/// decrements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// `n`: move further into scrollback (toward `-∞` line index).
    Older,
    /// `N`: move back toward the live bottom.
    Newer,
}

#[derive(Debug, Clone)]
struct Hit {
    /// REQ-608 row index; negative for scrollback rows.
    line_index: i64,
    /// A match crossing a soft-wrap edge carries one segment per touched
    /// row.
    col_spans: Vec<ColSpan>,
    /// The history point the indices count from.
    anchor: Option<ViewportAnchor>,
}

impl Search {
    /// Opens the bar on an empty query, leaving any earlier search.
    pub fn compose(&mut self) -> SearchOutput {
        let output = self.close();
        self.mode = Mode::Composing;
        output
    }

    pub fn close(&mut self) -> SearchOutput {
        SearchOutput {
            cancel: std::mem::take(self).stream,
            ..SearchOutput::default()
        }
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        self.mode != Mode::Off
    }

    /// `None` leaves the key to the program, as it does every release.
    #[must_use]
    pub fn key(&mut self, event: &KeyEvent, shadow: &ShadowScreen) -> Option<SearchOutput> {
        if event.kind == KeyEventKind::Release {
            return None;
        }
        let text = event.text.as_deref().unwrap_or_default();
        match (self.mode, &event.key) {
            (Mode::Off, _) => None,
            (_, Key::Named(NamedKey::Escape)) => Some(self.close()),
            (Mode::Composing, Key::Named(NamedKey::Enter)) => {
                // The daemon would refuse an empty query.
                Some(if self.query.is_empty() {
                    self.close()
                } else {
                    self.submit()
                })
            }
            (Mode::Composing, Key::Named(NamedKey::Backspace)) => {
                self.query.pop();
                Some(SearchOutput::default())
            }
            // A chord the query has no use for, such as Ctrl+C.
            _ if text.is_empty() || text.contains(char::is_control) => None,
            _ => self.text(text, shadow),
        }
    }

    /// Text typed or committed by an input method; `None` leaves it to the
    /// program.
    #[must_use]
    pub fn text(&mut self, text: &str, shadow: &ShadowScreen) -> Option<SearchOutput> {
        match (self.mode, text) {
            // Taken whatever it holds: a line break in it would run at the
            // program what was meant for the query.
            (Mode::Composing, _) => {
                self.query.extend(text.chars().filter(|c| !c.is_control()));
                Some(SearchOutput::default())
            }
            // vim's direction: `n` is deeper into scrollback.
            (Mode::Active, "n") => Some(self.walk(Direction::Older, shadow)),
            (Mode::Active, "N") => Some(self.walk(Direction::Newer, shadow)),
            _ => None,
        }
    }

    fn submit(&mut self) -> SearchOutput {
        SearchOutput {
            cancel: self.stream.take(),
            open: Some(SearchToDaemonMsg::Query {
                query: self.query.clone(),
                options: SearchOptions::default(),
                source: SearchSource::Scrollback,
                session: None,
            }),
            view: None,
        }
    }

    pub fn opened(&mut self, stream: StreamId) {
        self.activate();
        self.stream = Some(stream);
    }

    /// No stream was opened for the query; `reason` shows where the
    /// daemon's own error would.
    pub fn refused(&mut self, reason: String) {
        self.activate();
        self.error = Some(reason);
    }

    fn activate(&mut self) {
        *self = Self {
            mode: Mode::Active,
            query: std::mem::take(&mut self.query),
            ..Self::default()
        };
    }

    /// Whether the hit belongs to this search. One already on its way when
    /// its stream was canceled does not.
    #[must_use]
    pub fn hit(&mut self, stream: StreamId, item: SearchToClientMsg) -> bool {
        let SearchToClientMsg::Match {
            line_index,
            col_spans,
            anchor,
            ..
        } = item;
        let ours = self.stream == Some(stream);
        if ours {
            self.matches.push(Hit {
                line_index,
                col_spans,
                anchor,
            });
        }
        ours
    }

    /// The stream's terminal; `None` when it was not this search's. A
    /// clean one jumps to the youngest hit, as kitty / less do on
    /// `/foo<Enter>`.
    #[must_use]
    pub fn ended(
        &mut self,
        stream: StreamId,
        outcome: Result<(), String>,
        shadow: &ShadowScreen,
    ) -> Option<SearchOutput> {
        self.stream.take_if(|ours| *ours == stream)?;
        self.error = outcome.err();
        Some(if self.error.is_none() && self.current.is_none() {
            self.walk(Direction::Older, shadow)
        } else {
            SearchOutput::default()
        })
    }

    fn walk(&mut self, direction: Direction, shadow: &ShadowScreen) -> SearchOutput {
        let Some(next) = next_search_index(self.current, self.matches.len(), direction) else {
            return SearchOutput::default();
        };
        self.current = Some(next);
        let rows = shadow.screen().rows();
        // Requested even when the shadow already shows the hit: a step
        // still in flight may have moved the daemon's view off it.
        SearchOutput {
            view: Some(hit_navigation(
                &self.matches[next],
                ViewportPosition::shown(shadow),
                rows,
                shadow.viewport_max().saturating_sub(u32::from(rows)),
            )),
            ..SearchOutput::default()
        }
    }

    /// The hits on the shown screen.
    #[must_use]
    pub fn visible_hits(&self, shadow: &ShadowScreen) -> Vec<VisibleHit> {
        visible_hit_spans(
            &self.matches,
            self.current,
            shadow.viewport_anchor(),
            shadow.viewport(),
            shadow.screen().rows(),
        )
    }

    /// The bar's one line; empty when closed.
    #[must_use]
    pub fn label(&self) -> String {
        let query = &self.query;
        match self.mode {
            Mode::Off => String::new(),
            Mode::Composing => format!("find: {query}_"),
            Mode::Active => {
                if let Some(err) = self.error.as_deref() {
                    return format!("find: {query}  error: {err}");
                }
                let total = self.matches.len();
                if self.stream.is_some() {
                    return format!("find: {query}  ({total}…)");
                }
                if total == 0 {
                    return format!("find: {query}  no matches");
                }
                match self.current {
                    Some(i) => format!("find: {query}  {}/{total}", i + 1),
                    None => format!("find: {query}  {total} matches"),
                }
            }
        }
    }
}

/// Wraps at both ends, matching kitty / wezterm. `matches` is
/// newest-first, so a first `n` starts at the youngest hit and a first
/// `N` at the oldest.
const fn next_search_index(
    current: Option<usize>,
    len: usize,
    direction: Direction,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, direction) {
        (None, Direction::Older) => 0,
        (None, Direction::Newer) => len - 1,
        (Some(i), Direction::Older) => (i + 1) % len,
        (Some(i), Direction::Newer) => (i + len - 1) % len,
    })
}

/// The first painted segment's row, not the logical line's top: a
/// stitched line's match may start rows below `line_index`, and centering
/// the top could leave the highlight off-screen.
fn search_hit_anchor_line(hit: &Hit) -> i64 {
    hit.col_spans
        .first()
        .map_or(hit.line_index, |seg| seg.line_index)
}

/// The `Viewport` request that brings `hit` into view. Computed in the
/// newer of the hit's frame and the view's: projecting into the older one
/// can carry a scrollback hit across `0`, which the daemon reads as the
/// live bottom, or leave a hit found on the live screen at `0` after it
/// scrolled into history.
fn hit_navigation(
    hit: &Hit,
    shown: ViewportPosition,
    rows: u16,
    max_scroll: u32,
) -> ViewportPosition {
    let shift = hit_shift(hit, shown.anchor);
    let in_view_frame = match shift {
        Some(shift) => hit.anchor.is_none() || shift >= 0 && shown.anchor.is_some(),
        None => false,
    };
    let (line, anchor, max_scroll) = if in_view_frame {
        let shift = shift.unwrap_or(0);
        (
            search_hit_anchor_line(hit) - shift,
            shown.anchor,
            max_scroll,
        )
    } else {
        // The view's maximum belongs to its own, older frame; the daemon
        // clamps, and answers a stale generation with the live bottom.
        (search_hit_anchor_line(hit), hit.anchor, u32::MAX)
    };
    ViewportPosition {
        offset: viewport_for_hit(line, rows, max_scroll),
        anchor,
    }
}

/// Rows to take off a hit's indices to count them from the bottom `frame`
/// names; a hit computed after a push that `frame` predates shifts the
/// other way. Unanchored on either side, the hit projects as reported.
/// `None` for a hit from another generation: the lines it named are gone.
fn hit_shift(hit: &Hit, frame: Option<ViewportAnchor>) -> Option<i64> {
    match hit.anchor.zip(frame) {
        Some((at, frame)) => at.rows_until(frame),
        None => Some(0),
    }
}

/// Off-screen segments are dropped; n/N scrolls the viewport to bring one
/// into view on demand.
fn visible_hit_spans(
    matches: &[Hit],
    current: Option<usize>,
    frame: Option<ViewportAnchor>,
    viewport: u32,
    rows: u16,
) -> Vec<VisibleHit> {
    let mut spans = Vec::new();
    for (idx, hit) in matches.iter().enumerate() {
        let is_current = current == Some(idx);
        let Some(shift) = hit_shift(hit, frame) else {
            continue;
        };
        for seg in &hit.col_spans {
            if seg.col_end <= seg.col_start {
                continue;
            }
            let Some(row) = composed_row_for_line(seg.line_index - shift, viewport, rows) else {
                continue;
            };
            spans.push(VisibleHit {
                row,
                col_start: seg.col_start,
                col_end: seg.col_end,
                is_current,
            });
        }
    }
    spans
}

#[cfg(test)]
mod tests;
