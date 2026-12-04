//! An oracle for [`Grid::reflow`] that holds one buffer per row, the
//! plain shape [`PackedRows`] flattens: the cold-tier model test checks
//! the grid and the returned [`ReflowRemap`] against it in every field.

use crate::*;

fn packed(rows: &[Vec<Cell>]) -> PackedRows {
    let mut out = PackedRows::default();
    for row in rows {
        out.push(row);
    }
    out
}

impl Grid {
    pub(crate) fn reflow_reference(&mut self, rows: u16, cols: u16) -> Option<ReflowRemap> {
        let rows = rows.max(1);
        let cols = cols.max(1);
        if rows == self.screen.rows && cols == self.screen.cols {
            return None;
        }
        if self.screen.on_alternate_screen() {
            self.resize(rows, cols);
            return None;
        }
        self.pending_bidi.discard();

        let was_full_vertical =
            self.margins.top == 0 && self.margins.bottom + 1 == self.screen.rows;
        let was_full_horizontal =
            self.margins.left == 0 && self.margins.right + 1 == self.screen.cols;

        let sb_len = self.screen.scrollback().len();
        let base_abs = self
            .scrollback_total_pushed
            .saturating_sub(u64::try_from(sb_len).unwrap_or(u64::MAX));

        let old_rows = self.screen.rows;
        let old_cols = self.screen.cols;
        let old_cursor_col = self.screen.cursor.col;
        let blank = self.prompt_redraw_rows();
        let mut live_extent = usize::from(self.screen.cursor.row) + 1;
        for r in (0..old_rows).rev() {
            if blank.as_ref().is_some_and(|b| b.contains(&r)) {
                continue;
            }
            let row = self.screen.row_content(r).unwrap_or(&[]);
            if row.iter().any(|c| *c != Cell::default()) {
                live_extent = live_extent.max(usize::from(r) + 1);
                break;
            }
        }
        let mut combined: Vec<Vec<Cell>> = Vec::with_capacity(sb_len + live_extent);
        let mut continued: Vec<bool> = Vec::with_capacity(sb_len + live_extent);
        let old_cols_usize = usize::from(old_cols);
        for (i, (cells, cont)) in self
            .screen
            .rows_with_wrap(AltScreenRows::Include)
            .take(sb_len + live_extent)
            .enumerate()
        {
            let screen_row = i.checked_sub(sb_len).and_then(|r| u16::try_from(r).ok());
            if screen_row.is_some_and(|r| blank.as_ref().is_some_and(|b| b.contains(&r))) {
                combined.push(vec![Cell::default(); old_cols_usize]);
                continued.push(false);
                continue;
            }
            let blank_end = blank.as_ref().map(|b| b.end);
            let cont = cont && (blank_end.is_none() || screen_row != blank_end);
            let mut row = cells.to_vec();
            if i < sb_len {
                row.resize(old_cols_usize, Cell::default());
            }
            combined.push(row);
            continued.push(cont);
        }

        let spans = logical_line_spans(&continued);
        let mut line_of_row: Vec<usize> = vec![0; combined.len()];
        for (li, &(start, end)) in spans.iter().enumerate() {
            for slot in &mut line_of_row[start..=end] {
                *slot = li;
            }
        }

        let cursor_combined = sb_len + usize::from(self.screen.cursor.row);
        let cursor_line = line_of_row.get(cursor_combined).copied().unwrap_or(0);
        let cursor_run_index = {
            let (start, end) = spans[cursor_line];
            let mut j = 0usize;
            for k in start..cursor_combined {
                let contribution = if k < end {
                    self.nontail_contribution(&combined[k], &combined[k + 1])
                        .len()
                } else {
                    combined[k].len()
                };
                j += contribution;
            }
            j + usize::from(self.screen.cursor.col)
        };

        let mut out_rows: Vec<Vec<Cell>> = Vec::with_capacity(combined.len());
        let mut out_continued: Vec<bool> = Vec::with_capacity(combined.len());
        let mut new_line_start: Vec<usize> = Vec::with_capacity(spans.len());
        let mut new_row_of_old: Vec<usize> = Vec::with_capacity(combined.len());
        let mut row_starts: Vec<usize> = Vec::new();
        let mut dropped: Vec<usize> = Vec::new();
        let mut cursor_phys = (0usize, 0usize);
        let blocks = self.whole_sized_blocks(&packed(&combined));
        let mut landing = Landing::default();
        for (li, &(start, end)) in spans.iter().enumerate() {
            new_line_start.push(out_rows.len());
            let run = self.stitch_logical_line_reference(&combined, start, end);
            let line_first = out_rows.len();
            let target = (li == cursor_line).then_some(cursor_run_index);
            row_starts.clear();
            dropped.clear();
            if let Some((lr, lc)) = self.rewrap_run_reference(
                &run,
                cols,
                &mut out_rows,
                &mut out_continued,
                target,
                &mut row_starts,
                &mut dropped,
            ) {
                cursor_phys = (line_first + lr, lc);
            }
            let mut off = 0usize;
            for k in start..=end {
                let within = row_starts.partition_point(|&s| s <= off).saturating_sub(1);
                new_row_of_old.push(line_first + within);
                let len = if k < end {
                    self.nontail_contribution(&combined[k], &combined[k + 1])
                        .len()
                } else {
                    combined[k].len()
                };
                landing.rows.push(LandedRow { line: li, off, len });
                off += len;
            }
            landing.lines.push(LandedLine {
                first_row: line_first,
                row_starts: row_starts.clone(),
                dropped: dropped.clone(),
            });
        }
        for &(k, c, scale, block_w) in &blocks {
            let cells = (0..scale).flat_map(|dr| (0..block_w).map(move |dc| (k + dr, c + dc)));
            let primary = landing.at(k, c);
            let moved_whole = primary.is_some_and(|(pr, pc)| {
                cells
                    .clone()
                    .all(|(ok, oc)| landing.at(ok, oc) == Some((pr + ok - k, pc + oc - c)))
            });
            if !moved_whole {
                for (r, c) in cells.filter_map(|(ok, oc)| landing.at(ok, oc)) {
                    self.drop_cell_sizing(&mut out_rows[r], c);
                }
            }
        }
        let total_new = out_rows.len();

        let win_start = total_new.saturating_sub(usize::from(rows));

        let cols_usize = usize::from(cols);
        let rows_usize = usize::from(rows);
        let history: Vec<(Vec<Cell>, bool)> = (0..win_start)
            .map(|phys| {
                let row = &out_rows[phys];
                let occ = row
                    .iter()
                    .rposition(|c| *c != Cell::default())
                    .map_or(0, |i| i + 1);
                (row[..occ].to_vec(), out_continued[phys])
            })
            .collect();
        let mut viewport_cells = vec![Cell::default(); rows_usize * cols_usize];
        let mut viewport_soft_wrap = vec![false; rows_usize];
        for r in 0..rows_usize {
            let phys = win_start + r;
            if phys < total_new {
                viewport_cells[r * cols_usize..(r + 1) * cols_usize]
                    .copy_from_slice(&out_rows[phys]);
                viewport_soft_wrap[r] = out_continued[phys];
            }
        }
        self.screen.install_ring(
            rows,
            cols,
            history.iter().map(|(row, wrap)| (row.as_slice(), *wrap)),
            &viewport_cells,
            &viewport_soft_wrap,
        );

        let cursor_row = cursor_phys.0.saturating_sub(win_start).min(rows_usize - 1);
        self.screen.cursor.row = u16::try_from(cursor_row).unwrap_or(rows - 1);
        self.screen.cursor.col = u16::try_from(cursor_phys.1)
            .unwrap_or(cols - 1)
            .min(cols - 1);
        if blank.is_some() {
            self.screen.cursor.col = old_cursor_col.min(cols - 1);
        }
        self.screen.cursor.pending_wrap = false;

        self.scrollback_total_pushed =
            base_abs.saturating_add(u64::try_from(win_start).unwrap_or(u64::MAX));
        for mark in self.prompt_marks.iter_mut() {
            let Some(j) = mark.line.checked_sub(base_abs) else {
                continue;
            };
            let Ok(j) = usize::try_from(j) else { continue };
            if let Some(&li) = line_of_row.get(j) {
                mark.line =
                    base_abs.saturating_add(u64::try_from(new_line_start[li]).unwrap_or(u64::MAX));
            }
        }
        self.shell_prompt
            .remap_output_start(base_abs, &continued, |j| {
                line_of_row.get(j).map(|&li| new_line_start[li])
            });
        self.prune_evicted_marks();

        self.screen.retrack_geometry(rows, cols);
        self.finish_geometry_change(rows, cols, was_full_vertical, was_full_horizontal);

        Some(ReflowRemap {
            old_sb_len: sb_len,
            new_win_start: win_start,
            new_total: total_new,
            new_sb_len: self.screen.scrollback().len(),
            new_row_of_old,
            cleared: blank.map(|b| sb_len + usize::from(b.start)..sb_len + usize::from(b.end)),
        })
    }

    fn stitch_logical_line_reference(
        &self,
        combined: &[Vec<Cell>],
        start: usize,
        end: usize,
    ) -> Vec<Cell> {
        let mut run: Vec<Cell> = Vec::new();
        for k in start..=end {
            if k < end {
                run.extend_from_slice(self.nontail_contribution(&combined[k], &combined[k + 1]));
            } else {
                run.extend_from_slice(&combined[k]);
            }
        }
        while run.last().is_some_and(|c| *c == Cell::default()) {
            run.pop();
        }
        run
    }

    fn rewrap_run_reference(
        &self,
        run: &[Cell],
        cols: u16,
        out_rows: &mut Vec<Vec<Cell>>,
        out_continued: &mut Vec<bool>,
        cursor_target: Option<usize>,
        row_starts: &mut Vec<usize>,
        dropped: &mut Vec<usize>,
    ) -> Option<(usize, usize)> {
        let cols_usize = usize::from(cols);
        let mut cur: Vec<Cell> = Vec::with_capacity(cols_usize);
        let mut rows_pushed = 0usize;
        let mut first = true;
        let mut cursor_pos = None;
        let mut i = 0usize;
        row_starts.push(0);
        while i < run.len() {
            let cell = run[i];
            let has_spacer = i + 1 < run.len() && matches!(run[i + 1].grapheme, Grapheme::Spacer);
            if has_spacer && self.screen.grapheme_width(cell.grapheme) == 2 {
                if cols_usize < 2 {
                    dropped.push(i);
                    i += 2;
                    continue;
                }
                if cur.len() + 2 > cols_usize {
                    pad_and_push_reference(
                        &mut cur,
                        cols_usize,
                        out_rows,
                        out_continued,
                        &mut first,
                    );
                    rows_pushed += 1;
                    row_starts.push(i);
                }
                if cursor_target == Some(i) {
                    cursor_pos = Some((rows_pushed, cur.len()));
                }
                if cursor_target == Some(i + 1) {
                    cursor_pos = Some((rows_pushed, cur.len() + 1));
                }
                cur.push(cell);
                cur.push(run[i + 1]);
                i += 2;
            } else {
                if cur.len() + 1 > cols_usize {
                    pad_and_push_reference(
                        &mut cur,
                        cols_usize,
                        out_rows,
                        out_continued,
                        &mut first,
                    );
                    rows_pushed += 1;
                    row_starts.push(i);
                }
                if cursor_target == Some(i) {
                    cursor_pos = Some((rows_pushed, cur.len()));
                }
                cur.push(cell);
                i += 1;
            }
        }
        let last_col = cur.len();
        pad_and_push_reference(&mut cur, cols_usize, out_rows, out_continued, &mut first);
        if cursor_target.is_some() && cursor_pos.is_none() {
            cursor_pos = Some((rows_pushed, last_col.min(cols_usize.saturating_sub(1))));
        }
        cursor_pos
    }
}

fn pad_and_push_reference(
    cur: &mut Vec<Cell>,
    cols: usize,
    out_rows: &mut Vec<Vec<Cell>>,
    out_continued: &mut Vec<bool>,
    first: &mut bool,
) {
    cur.resize(cols, Cell::default());
    out_rows.push(std::mem::take(cur));
    out_continued.push(!*first);
    *first = false;
}

proptest::proptest! {
    /// Rows pushed whole, padded or clipped to a width, or built cell by
    /// cell, read back as one buffer per row holds them, from any
    /// reservation, including ones the rows outgrow.
    #[test]
    fn packed_rows_read_back_as_pushed(
        reserve in 0usize..48,
        pushes in proptest::collection::vec(
            (proptest::collection::vec(b'!'..=b'~', 0..20), 0usize..20, 0u8..3),
            0..32,
        ),
    ) {
        let mut rows = PackedRows::with_capacity(0, reserve);
        let mut model: Vec<Vec<Cell>> = Vec::new();
        for (text, width, how) in pushes {
            let cells: Vec<Cell> = text
                .iter()
                .map(|&b| Cell { grapheme: Grapheme::Ascii(b), ..Cell::default() })
                .collect();
            let mut padded = cells[..cells.len().min(width)].to_vec();
            padded.resize(width, Cell::default());
            match how {
                0 => {
                    rows.push(&cells);
                    model.push(cells);
                }
                1 => {
                    rows.push_padded(&cells, width);
                    model.push(padded);
                }
                _ => {
                    for &cell in &cells {
                        rows.push_cell(cell);
                    }
                    rows.finish_padded(width);
                    model.push(padded);
                }
            }
        }
        proptest::prop_assert_eq!(rows.len(), model.len());
        for (k, want) in model.iter().enumerate() {
            proptest::prop_assert_eq!(&rows[k], want.as_slice());
        }
    }
}

proptest::proptest! {
    /// A reused run reads back as the last line extended into it, from
    /// any earlier contents and through any growth.
    #[test]
    fn cell_run_reads_back_the_last_line(
        lines in proptest::collection::vec(
            proptest::collection::vec(proptest::collection::vec(b'!'..=b'~', 0..40), 0..6),
            1..8,
        ),
    ) {
        let mut run = CellRun::default();
        for line in &lines {
            run.len = 0;
            let mut model = Vec::new();
            for part in line {
                let cells: Vec<Cell> = part
                    .iter()
                    .map(|&b| Cell { grapheme: Grapheme::Ascii(b), ..Cell::default() })
                    .collect();
                run.extend_from_slice(&cells);
                model.extend(cells);
            }
            proptest::prop_assert_eq!(&*run, model.as_slice());
        }
    }
}

/// Spec: on Linux, re-wrapping one soft-wrapped line as long as the whole
/// ring, resize after resize, leaves none of its working memory resident.
/// Reads the process's resident set, so it assumes a process of its own,
/// as nextest runs it.
#[cfg(target_os = "linux")]
#[test]
fn reflowing_a_ring_long_line_leaves_nothing_resident() {
    fn rss() -> usize {
        let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
        let pages: usize = statm.split_whitespace().nth(1).unwrap().parse().unwrap();
        pages * paged_cells::page_bytes()
    }
    let mut grid = Grid::new(24, 80);
    let line: Vec<u8> = (0..(DEFAULT_SCROLLBACK_ROWS + 24) * 80)
        .map(|i| b'a' + (i % 26) as u8)
        .collect();
    felis_vt::Parser::new().advance(&mut grid, &line);
    drop(line);
    let ring = (DEFAULT_SCROLLBACK_ROWS + 24) * 80 * size_of::<Cell>();
    let mut first = None;
    for cycle in 0..6 {
        grid.reflow(24, if cycle % 2 == 0 { 100 } else { 80 });
        let now = rss();
        let first = *first.get_or_insert(now);
        assert!(
            now < first + ring / 4,
            "reflow {cycle}: {now} bytes resident, {first} after the first"
        );
    }
}
