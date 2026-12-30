use felis_protocol::messages::{KeyLocation, KeyMods};

use super::*;

fn stream(id: u64) -> StreamId {
    StreamId::new(id).expect("a nonzero id")
}

fn screen() -> ShadowScreen {
    ShadowScreen::new(24, 80)
}

fn key(key: Key, text: Option<&str>) -> KeyEvent {
    KeyEvent {
        key,
        text: text.map(str::to_owned),
        mods: KeyMods::empty(),
        kind: KeyEventKind::Press,
        location: KeyLocation::Standard,
        unshifted: None,
        base_layout: None,
    }
}

fn typed(search: &mut Search, text: &str) -> Option<SearchOutput> {
    search.key(&key(Key::Character(text.into()), Some(text)), &screen())
}

fn named(search: &mut Search, name: NamedKey) -> Option<SearchOutput> {
    search.key(&key(Key::Named(name), None), &screen())
}

fn found(line_index: i64) -> SearchToClientMsg {
    SearchToClientMsg::Match {
        line_index,
        text: String::new(),
        byte_spans: Vec::new(),
        col_spans: vec![ColSpan {
            line_index,
            col_start: 0,
            col_end: 1,
        }],
        anchor: None,
    }
}

/// The query Enter asked to open.
fn submitted(output: Option<SearchOutput>) -> String {
    let SearchToDaemonMsg::Query { query, .. } = output.expect("consumed").open.expect("opened");
    query
}

/// `foo` submitted as stream 1.
fn searching() -> Search {
    let mut search = Search::default();
    drop(search.compose());
    assert!(search.text("foo", &screen()).is_some());
    assert_eq!(submitted(named(&mut search, NamedKey::Enter)), "foo");
    search.opened(stream(1));
    search
}

#[test]
fn a_closed_search_takes_no_key_and_shows_nothing() {
    let mut search = Search::default();
    assert_eq!(typed(&mut search, "n"), None);
    assert_eq!(named(&mut search, NamedKey::Escape), None);
    assert_eq!(search.text("日本語", &screen()), None);
    assert_eq!(search.label(), "");
}

#[test]
fn typed_and_committed_text_edit_the_query() {
    let mut search = Search::default();
    drop(search.compose());
    assert!(typed(&mut search, "a").is_some());
    assert!(search.text("日本語", &screen()).is_some());
    assert!(named(&mut search, NamedKey::Backspace).is_some());
    assert_eq!(search.label(), "find: a日本_");
    assert_eq!(submitted(named(&mut search, NamedKey::Enter)), "a日本");
}

#[test]
fn a_committed_line_break_stays_out_of_the_query_and_of_the_program() {
    let mut search = Search::default();
    drop(search.compose());
    assert!(search.text("ls\n", &screen()).is_some());
    assert_eq!(search.label(), "find: ls_");
    assert_eq!(typed(&mut search, "\u{3}"), None, "Ctrl+C is the program's");
}

#[test]
fn a_release_edits_nothing() {
    let mut search = Search::default();
    drop(search.compose());
    assert!(typed(&mut search, "a").is_some());
    let release = KeyEvent {
        kind: KeyEventKind::Release,
        ..key(Key::Named(NamedKey::Backspace), None)
    };
    assert_eq!(search.key(&release, &screen()), None);
    assert_eq!(search.label(), "find: a_");
}

#[test]
fn enter_on_an_empty_query_closes_the_bar() {
    let mut search = Search::default();
    drop(search.compose());
    let output = named(&mut search, NamedKey::Enter);
    assert_eq!(output, Some(SearchOutput::default()));
    assert!(!search.is_open());
}

#[test]
fn the_label_follows_the_search_and_a_clean_end_jumps_to_the_youngest_hit() {
    let mut search = searching();
    assert_eq!(search.label(), "find: foo  (0…)");
    for line in [-1, -3, -5] {
        assert!(search.hit(stream(1), found(line)));
    }
    assert_eq!(search.label(), "find: foo  (3…)");
    let output = search.ended(stream(1), Ok(()), &screen()).expect("ours");
    assert!(output.view.is_some());
    assert_eq!(search.label(), "find: foo  1/3");
    assert!(typed(&mut search, "n").is_some());
    assert_eq!(search.label(), "find: foo  2/3");
    assert!(typed(&mut search, "N").is_some());
    assert_eq!(search.label(), "find: foo  1/3");
    assert_eq!(
        typed(&mut search, "x"),
        None,
        "any other key is the program's"
    );
}

#[test]
fn a_search_that_finds_nothing_says_so_and_moves_nothing() {
    let mut search = searching();
    let output = search.ended(stream(1), Ok(()), &screen());
    assert_eq!(output, Some(SearchOutput::default()));
    assert_eq!(search.label(), "find: foo  no matches");
}

#[test]
fn a_failure_outranks_the_hits_that_came_before_it() {
    let mut search = searching();
    assert!(search.hit(stream(1), found(-1)));
    let output = search.ended(stream(1), Err("too large".into()), &screen());
    assert_eq!(output, Some(SearchOutput::default()));
    assert_eq!(search.label(), "find: foo  error: too large");
}

#[test]
fn a_query_refused_before_the_wire_shows_the_reason_and_holds_no_stream() {
    let mut search = searching();
    search.refused("over the limit".into());
    assert_eq!(search.label(), "find: foo  error: over the limit");
    assert_eq!(search.close(), SearchOutput::default());
}

#[test]
fn leaving_a_running_search_cancels_its_stream() {
    let canceled = SearchOutput {
        cancel: Some(stream(1)),
        ..SearchOutput::default()
    };
    assert_eq!(named(&mut searching(), NamedKey::Escape), Some(canceled));
    assert_eq!(searching().compose().cancel, Some(stream(1)));
}

#[test]
fn what_a_canceled_search_still_sends_stays_out_of_the_next() {
    let mut search = searching();
    drop(search.compose());
    assert!(search.text("bar", &screen()).is_some());
    assert!(!search.hit(stream(1), found(-1)));
    assert_eq!(submitted(named(&mut search, NamedKey::Enter)), "bar");
    search.opened(stream(2));
    assert!(!search.hit(stream(1), found(-1)));
    assert_eq!(search.ended(stream(1), Ok(()), &screen()), None);
    assert_eq!(search.label(), "find: bar  (0…)");
}

/// The soft-wrap-stitched shape `advance_search_hit` anchors on: one
/// segment per row, starting `first_seg_offset` rows below the
/// logical line's top.
fn stitched_hit(line_index: i64, first_seg_offset: i64, segments: u8) -> Hit {
    Hit {
        line_index,
        col_spans: (0..i64::from(segments))
            .map(|i| ColSpan {
                line_index: line_index + first_seg_offset + i,
                col_start: 2,
                col_end: 6,
            })
            .collect(),
        anchor: None,
    }
}

proptest::proptest! {
    /// `n` and `N` are inverse steps of one cycle over the whole hit
    /// list, and `matches` is newest-first, so a first `n` opens at
    /// the youngest hit and a first `N` at the oldest.
    #[test]
    fn next_search_index_walks_one_cycle_in_both_directions(
        len in 1_usize..=64,
        offset in 0_usize..=64,
    ) {
        let start = offset % len;
        proptest::prop_assert_eq!(next_search_index(None, len, Direction::Older), Some(0));
        proptest::prop_assert_eq!(
            next_search_index(None, len, Direction::Newer),
            Some(len - 1),
        );
        for (forward, back) in [
            (Direction::Older, Direction::Newer),
            (Direction::Newer, Direction::Older),
        ] {
            let mut visited = Vec::with_capacity(len);
            let mut current = Some(start);
            for _ in 0..len {
                let next = next_search_index(current, len, forward);
                proptest::prop_assert_eq!(next_search_index(next, len, back), current);
                current = next;
                visited.push(next.expect("a non-empty list always has a next hit"));
            }
            proptest::prop_assert_eq!(current, Some(start), "the walk must close the cycle");
            visited.sort_unstable();
            visited.dedup();
            proptest::prop_assert_eq!(visited.len(), len, "every hit must be reachable once");
        }
    }

    #[test]
    fn next_search_index_has_nothing_to_pick_without_matches(
        current in proptest::option::of(0_usize..=64),
        newer in proptest::bool::ANY,
    ) {
        let direction = if newer { Direction::Newer } else { Direction::Older };
        proptest::prop_assert_eq!(next_search_index(current, 0, direction), None);
    }
}

const fn at(pushed: u64, generation: u64) -> ViewportAnchor {
    ViewportAnchor { pushed, generation }
}

fn anchored(line_index: i64, anchor: Option<ViewportAnchor>) -> Hit {
    Hit {
        anchor,
        ..stitched_hit(line_index, 0, 1)
    }
}

#[test]
fn a_hit_keeps_its_row_while_output_grows_the_browsed_offset() {
    // Found at -6 with the view at 5: row 0 of the browsed screen.
    // Three pushes later the same lines sit at offset 8.
    let hit = anchored(-6, Some(at(10, 0)));
    let row_of = |frame, viewport| {
        visible_hit_spans(std::slice::from_ref(&hit), None, frame, viewport, 24)[0].row
    };
    assert_eq!(row_of(Some(at(10, 0)), 6), 0);
    assert_eq!(row_of(Some(at(13, 0)), 9), 0);
}

#[test]
fn a_hit_found_after_the_view_last_moved_shifts_the_other_way() {
    let hit = anchored(-9, Some(at(13, 0)));
    assert_eq!(
        visible_hit_spans(&[hit], None, Some(at(10, 0)), 6, 24)[0].row,
        0,
        "-9 three pushes on is -6 in the older frame",
    );
}

#[test]
fn a_hit_from_another_generation_is_not_painted() {
    let hit = anchored(-6, Some(at(10, 0)));
    assert_eq!(
        visible_hit_spans(&[hit], None, Some(at(13, 1)), 6, 24),
        Vec::<VisibleHit>::new()
    );
}

#[test]
fn navigating_to_a_hit_from_another_generation_names_its_own_anchor() {
    let hit = anchored(-6, Some(at(10, 0)));
    let shown = ViewportPosition {
        offset: 6,
        anchor: Some(at(13, 1)),
    };
    let request = hit_navigation(&hit, shown, 24, 100);
    assert_eq!(
        request.anchor,
        Some(at(10, 0)),
        "the daemon answers a stale one with live"
    );
}

#[test]
fn navigating_to_a_hit_names_the_hit_frame() {
    // In the shadow's older frame this hit would project to line 0,
    // a live-bottom target the daemon would not grow.
    let hit = anchored(-1, Some(at(11, 0)));
    let shown = ViewportPosition {
        offset: 0,
        anchor: None,
    };
    let request = hit_navigation(&hit, shown, 24, 100);
    assert_eq!(request.offset, 13);
    assert_eq!(request.anchor, Some(at(11, 0)));
}

#[test]
fn navigating_to_an_anchored_hit_leaves_the_clamp_to_the_daemon() {
    // The shadow's maximum of 1 predates the scrollback the hit lies in.
    let hit = anchored(-2, Some(at(11, 0)));
    let shown = ViewportPosition {
        offset: 1,
        anchor: Some(at(10, 0)),
    };
    let request = hit_navigation(&hit, shown, 24, 1);
    assert_eq!(request.offset, 14);
}

#[test]
fn navigating_to_a_hit_found_live_that_scrolled_into_history_browses_to_it() {
    // Found on live row 5; twenty pushes later it is scrollback line -15.
    let hit = anchored(5, Some(at(10, 0)));
    let shown = ViewportPosition {
        offset: 30,
        anchor: Some(at(30, 0)),
    };
    let request = hit_navigation(&hit, shown, 24, 100);
    assert_eq!(request.offset, 27);
    assert_eq!(request.anchor, Some(at(30, 0)));
}

/// The shadow may lag a step still in flight, so a hit it already
/// shows is requested anyway, at the offset it is shown at.
#[test]
fn navigating_to_a_hit_already_in_view_requests_the_shown_offset() {
    let hit = anchored(-13, Some(at(10, 0)));
    let shown = ViewportPosition {
        offset: 28,
        anchor: Some(at(13, 0)),
    };
    assert_eq!(hit_navigation(&hit, shown, 24, 100), shown);
}

/// The logical line's top may be a row where nothing is highlighted.
#[test]
fn search_hit_anchor_line_prefers_the_first_painted_segment() {
    assert_eq!(search_hit_anchor_line(&stitched_hit(-40, 3, 2)), -37);
    assert_eq!(
        search_hit_anchor_line(&Hit {
            line_index: -40,
            col_spans: Vec::new(),
            anchor: None,
        }),
        -40
    );
}

#[test]
fn visible_hit_spans_project_each_segment_and_tag_the_current_hit() {
    let matches = [stitched_hit(-5, 0, 2), stitched_hit(-2, 0, 1)];
    // `composed_row = line_index + K`.
    let spans = visible_hit_spans(&matches, Some(1), None, 5, 24);
    assert_eq!(spans.len(), 3);
    assert_eq!(
        spans.iter().map(|s| s.row).collect::<Vec<_>>(),
        vec![0, 1, 3]
    );
    assert_eq!(
        spans.iter().map(|s| s.is_current).collect::<Vec<_>>(),
        vec![false, false, true],
    );
    assert_eq!((spans[0].col_start, spans[0].col_end), (2, 6));
    let none_current = visible_hit_spans(&matches, None, None, 5, 24);
    assert!(none_current.iter().all(|s| !s.is_current));
}

/// Clamping them instead would paint a highlight over unrelated text.
#[test]
fn visible_hit_spans_drop_offscreen_segments_and_keep_the_visible_ones() {
    let spans = visible_hit_spans(&[stitched_hit(-6, 0, 2)], Some(0), None, 5, 24);
    assert_eq!(spans.len(), 1, "only the on-screen segment paints");
    assert_eq!(spans[0].row, 0);
    assert_eq!(
        visible_hit_spans(&[stitched_hit(-100, 0, 1)], Some(0), None, 5, 24),
        Vec::<VisibleHit>::new()
    );
}

#[test]
fn visible_hit_spans_skip_empty_column_ranges() {
    let empty = Hit {
        line_index: -1,
        col_spans: vec![
            ColSpan {
                line_index: -1,
                col_start: 4,
                col_end: 4,
            },
            ColSpan {
                line_index: -1,
                col_start: 6,
                col_end: 5,
            },
        ],
        anchor: None,
    };
    assert_eq!(
        visible_hit_spans(&[empty], Some(0), None, 5, 24),
        Vec::<VisibleHit>::new()
    );
}
