use std::ops::{Deref, DerefMut};

#[cfg(feature = "state-dump")]
use serde::{Deserialize, Serialize};

use crate::PromptMark;

/// The retained `OSC 133` marks, oldest first, front-pruned in amortized
/// O(1). A full ring evicts the oldest mark on nearly every scroll of a
/// shell-integrated session, and a `Vec::drain` from the front shifts the
/// whole list each time. `VecDeque` would not shift either, but cannot
/// lend the contiguous slice [`crate::Grid::prompt_marks`] returns.
#[derive(Debug, Clone, Default)]
#[cfg_attr(
    feature = "state-dump",
    derive(Serialize, Deserialize),
    serde(from = "Vec<PromptMark>", into = "Vec<PromptMark>")
)]
pub(crate) struct MarkList {
    marks: Vec<PromptMark>,
    /// Pruned marks still stored at the front; never more than the live
    /// ones, so the dead prefix at most doubles the storage.
    head: usize,
}

impl MarkList {
    pub(crate) fn push(&mut self, mark: PromptMark) {
        self.marks.push(mark);
    }

    /// Drops the `n` oldest marks. Panics past the live length, like
    /// `Vec::drain`.
    pub(crate) fn prune_front(&mut self, n: usize) {
        assert!(n <= self.len(), "pruning {n} of {} marks", self.len());
        self.head += n;
        if self.head * 2 >= self.marks.len() {
            self.marks.drain(..self.head);
            self.head = 0;
        }
    }
}

impl Deref for MarkList {
    type Target = [PromptMark];

    fn deref(&self) -> &[PromptMark] {
        &self.marks[self.head..]
    }
}

impl DerefMut for MarkList {
    fn deref_mut(&mut self) -> &mut [PromptMark] {
        &mut self.marks[self.head..]
    }
}

impl PartialEq for MarkList {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl Eq for MarkList {}

impl From<Vec<PromptMark>> for MarkList {
    fn from(marks: Vec<PromptMark>) -> Self {
        Self { marks, head: 0 }
    }
}

impl From<MarkList> for Vec<PromptMark> {
    fn from(mut list: MarkList) -> Self {
        list.marks.drain(..list.head);
        list.marks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PromptKind;

    fn mark(line: u64) -> PromptMark {
        PromptMark {
            line,
            kind: PromptKind::PromptStart,
            exit_code: None,
        }
    }

    #[test]
    fn pruning_keeps_the_younger_marks_in_order() {
        let mut list = MarkList::default();
        for line in 0..10 {
            list.push(mark(line));
        }
        list.prune_front(3);
        assert_eq!(
            list.iter().map(|m| m.line).collect::<Vec<_>>(),
            (3..10).collect::<Vec<_>>()
        );
        list.prune_front(4);
        list.push(mark(10));
        assert_eq!(
            list.iter().map(|m| m.line).collect::<Vec<_>>(),
            vec![7, 8, 9, 10]
        );
    }

    #[test]
    fn equality_and_conversion_ignore_the_pruned_prefix() {
        let mut pruned = MarkList::default();
        for line in 0..4 {
            pruned.push(mark(line));
        }
        pruned.prune_front(1);
        let fresh = MarkList::from(vec![mark(1), mark(2), mark(3)]);
        assert_eq!(pruned, fresh);
        assert_eq!(Vec::from(pruned), vec![mark(1), mark(2), mark(3)]);
    }

    #[test]
    fn dead_prefix_never_outgrows_the_live_marks() {
        let mut list = MarkList::default();
        for line in 0..1000 {
            list.push(mark(line));
            if line % 3 != 0 {
                list.prune_front(1);
            }
            assert!(list.head <= list.len());
        }
    }
}
