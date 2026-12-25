//! Virtualized directory view maintaining filtered/sorted row mappings, focus preservation,
//! selection state, and O(log N) type-ahead prefix search.

use std::cmp::Ordering;
use std::sync::Arc;

use rayon::prelude::*;

use crate::filter::FilterQuery;
use crate::model::{EntryRef, EntryStore};
use crate::selection::SelectionSet;
use crate::sort::{compare_entries, natural_cmp, SortColumn, SortDirection, SortSpec};

/// Virtualized projection over an immutable [`EntryStore`].
///
/// Maps visible row indices (`0..visible_len()`) to compact `u32` indices inside the shared
/// [`EntryStore`], maintaining parallel-filtered/sorted order, bitset selection state, focus
/// preservation across rebuilds, and O(log N) type-ahead prefix lookup when sorted by Name
/// ascending.
#[derive(Debug, Clone)]
pub struct DirectoryView {
    store: Arc<EntryStore>,
    // An unfiltered row order is shared with background projections of the same
    // directory. Typing and clearing a filter never sort that directory again.
    sorted_indices: Option<Arc<Vec<u32>>>,
    visible_indices: Arc<Vec<u32>>,
    folder_count: usize,
    show_hidden: bool,
    sort_spec: SortSpec,
    filter: FilterQuery,
    selection: SelectionSet,
}

impl DirectoryView {
    /// Creates a new [`DirectoryView`] over `store` with default sort (`Name`, `Ascending`,
    /// `folders_first: true`), hidden files hidden, and an empty filter, immediately populating
    /// visible rows.
    #[must_use]
    pub fn new(store: Arc<EntryStore>) -> Self {
        let mut view = Self {
            store,
            sorted_indices: None,
            visible_indices: Arc::default(),
            folder_count: 0,
            show_hidden: false,
            sort_spec: SortSpec::default(),
            filter: FilterQuery::default(),
            selection: SelectionSet::new(0),
        };
        view.rebuild();
        view
    }

    /// Replaces the backing [`EntryStore`] and rebuilds the view while preserving focused item
    /// identity (or clamping to the nearest valid row if the focused item disappeared).
    pub fn set_store(&mut self, store: Arc<EntryStore>) {
        let prev_caret = self.selection.caret();
        let prev_focused_name = self.focused_name().map(str::to_owned);
        self.store = store;
        self.sorted_indices = None;
        self.rebuild_with_focus(prev_caret, prev_focused_name.as_deref());
    }

    /// Controls whether entries with [`FileFlags::HIDDEN`](crate::FileFlags::HIDDEN) are visible.
    pub fn set_show_hidden(&mut self, show: bool) {
        if self.show_hidden != show {
            self.show_hidden = show;
            self.sorted_indices = None;
            self.rebuild();
        }
    }

    /// Updates the active sort, rebuilding only if it changed.
    pub fn set_sort(&mut self, spec: SortSpec) {
        if self.sort_spec != spec {
            self.sort_spec = spec;
            self.sorted_indices = None;
            self.rebuild();
        }
    }

    /// Updates filtering and preserves the source order.
    pub fn set_filter(&mut self, query: FilterQuery) {
        if self.filter != query {
            self.filter = query;
            self.rebuild();
        }
    }

    /// Apply simultaneous preference and query changes in a single projection.
    pub fn configure(&mut self, show_hidden: bool, spec: SortSpec, query: FilterQuery) {
        let reorder = self.show_hidden != show_hidden || self.sort_spec != spec;
        if !reorder && self.filter == query {
            return;
        }
        if reorder {
            self.sorted_indices = None;
        }
        self.show_hidden = show_hidden;
        self.sort_spec = spec;
        self.filter = query;
        self.rebuild();
    }

    /// Replaces the backing store and updates visibility, sort, and filter in a single rebuild.
    pub fn replace_store_and_configure(
        &mut self,
        store: Arc<EntryStore>,
        show_hidden: bool,
        spec: SortSpec,
        query: FilterQuery,
    ) {
        let prev_caret = self.selection.caret();
        let prev_focused_name = self.focused_name().map(str::to_owned);
        self.store = store;
        self.show_hidden = show_hidden;
        self.sort_spec = spec;
        self.filter = query;
        self.sorted_indices = None;
        self.rebuild_with_focus(prev_caret, prev_focused_name.as_deref());
    }

    /// Recomputes visible rows in parallel, sorts them, resizes [`SelectionSet`], and restores
    /// focus to the previously focused filename (or clamped previous row).
    pub fn rebuild(&mut self) {
        let prev_caret = self.selection.caret();
        let prev_focused_name = self.focused_name().map(str::to_owned);
        self.rebuild_with_focus(prev_caret, prev_focused_name.as_deref());
    }

    fn rebuild_with_focus(&mut self, prev_caret: Option<usize>, prev_focused_name: Option<&str>) {
        let store = &self.store;
        let total = store.len();
        let show_hidden = self.show_hidden;
        let filter = &self.filter;
        let sort_spec = self.sort_spec;

        if total == 0 {
            self.visible_indices = Arc::default();
            self.folder_count = 0;
            self.selection.clear();
            self.selection.resize(0);
            return;
        }

        const PARALLEL_THRESHOLD: usize = 4096;
        let sorted = self.sorted_indices.get_or_insert_with(|| {
            let total_u32 = u32::try_from(total).unwrap_or(u32::MAX);
            let keep = |&idx: &u32| show_hidden || !store.meta(idx).is_hidden();
            let compare = |&a: &u32, &b: &u32| compare_entries(store, a, b, sort_spec);
            let ordered = if total < PARALLEL_THRESHOLD {
                let mut rows: Vec<_> = (0..total_u32).filter(keep).collect();
                rows.sort_unstable_by(compare);
                rows
            } else {
                let mut rows: Vec<_> = (0..total_u32).into_par_iter().filter(keep).collect();
                rows.par_sort_unstable_by(compare);
                rows
            };
            Arc::new(ordered)
        });
        let visible = if filter.is_empty() {
            Arc::clone(sorted)
        } else {
            let matches = |&idx: &u32| store.get(idx).is_some_and(|entry| filter.matches(entry));
            let rows = if sorted.len() < PARALLEL_THRESHOLD {
                sorted.iter().copied().filter(matches).collect()
            } else {
                sorted.par_iter().copied().filter(matches).collect()
            };
            Arc::new(rows)
        };

        let folder_count = if sort_spec.folders_first {
            visible.partition_point(|&idx| store.meta(idx).is_dir())
        } else {
            0
        };

        self.visible_indices = visible;
        self.folder_count = folder_count;

        let new_len = self.visible_indices.len();
        let had_anchor = self.selection.anchor().is_some();
        self.selection.clear();
        self.selection.resize(new_len);

        if new_len == 0 {
            self.selection.set_caret(None);
            self.selection.set_anchor(None);
            return;
        }

        let restored_caret = prev_focused_name
            .and_then(|name| self.row_of_name(name))
            .or_else(|| prev_caret.map(|row| row.min(new_len - 1)));

        self.selection.set_caret(restored_caret);
        if had_anchor {
            self.selection.set_anchor(restored_caret);
        }
    }

    /// Returns the number of currently visible rows.
    #[must_use]
    #[inline]
    pub fn visible_len(&self) -> usize {
        self.visible_indices.len()
    }

    /// Returns the [`EntryRef`] displayed at visible `row`, or `None` if out of bounds.
    #[must_use]
    #[inline]
    pub fn visible_entry(&self, row: usize) -> Option<EntryRef<'_>> {
        let idx = *self.visible_indices.get(row)?;
        self.store.get(idx)
    }

    /// Returns the backing [`EntryStore`] index at visible `row`, or `None` if out of bounds.
    #[must_use]
    #[inline]
    pub fn entry_index_at_row(&self, row: usize) -> Option<u32> {
        self.visible_indices.get(row).copied()
    }

    /// Finds the next visible row starting at `start_row` (inclusive, wrapping around) whose
    /// filename starts with `prefix` (case-insensitive).
    ///
    /// Uses O(log N) binary search (`partition_point`) over sorted segments when sorted by
    /// [`SortColumn::Name`] + [`SortDirection::Ascending`] (accurately accounting for natural
    /// numeric ordering around trailing digit runs), and falls back to a linear wrap-around scan
    /// for all other sort modes.
    #[must_use]
    pub fn find_prefix(&self, prefix: &str, start_row: usize) -> Option<usize> {
        let len = self.visible_indices.len();
        if prefix.is_empty() || len == 0 {
            return None;
        }
        let start = if start_row >= len { 0 } else { start_row };

        if self.sort_spec.column == SortColumn::Name
            && self.sort_spec.direction == SortDirection::Ascending
        {
            if self.sort_spec.folders_first {
                let fc = self.folder_count;
                if start < fc {
                    // Cyclic order: folders [start..fc), files [fc..len), folders [0..start).
                    self.find_prefix_in_sorted_window(start, fc, prefix)
                        .or_else(|| self.find_prefix_in_sorted_window(fc, len, prefix))
                        .or_else(|| self.find_prefix_in_sorted_window(0, start, prefix))
                } else {
                    // Cyclic order: files [start..len), folders [0..fc), files [fc..start).
                    self.find_prefix_in_sorted_window(start, len, prefix)
                        .or_else(|| self.find_prefix_in_sorted_window(0, fc, prefix))
                        .or_else(|| self.find_prefix_in_sorted_window(fc, start, prefix))
                }
            } else {
                // Single sorted segment: [start..len) then [0..start).
                self.find_prefix_in_sorted_window(start, len, prefix)
                    .or_else(|| self.find_prefix_in_sorted_window(0, start, prefix))
            }
        } else {
            (start..len).chain(0..start).find(|&row| {
                starts_with_ignore_case(self.store.name(self.visible_indices[row]), prefix)
            })
        }
    }

    /// Returns a shared reference to the view's [`SelectionSet`].
    #[must_use]
    #[inline]
    pub fn selection(&self) -> &SelectionSet {
        &self.selection
    }

    /// Returns a mutable reference to the view's [`SelectionSet`].
    #[must_use]
    #[inline]
    pub fn selection_mut(&mut self) -> &mut SelectionSet {
        &mut self.selection
    }

    /// Returns the filename of the currently focused (caret) visible row, if any.
    #[must_use]
    #[inline]
    pub fn focused_name(&self) -> Option<&str> {
        let row = self.selection.caret()?;
        let idx = *self.visible_indices.get(row)?;
        Some(self.store.name(idx))
    }

    /// Returns the visible row index whose filename exactly equals `name`, if visible.
    #[must_use]
    pub fn row_of_name(&self, name: &str) -> Option<usize> {
        let len = self.visible_indices.len();
        if len == 0 {
            return None;
        }
        if self.sort_spec.column == SortColumn::Name {
            if self.sort_spec.folders_first {
                self.find_exact_name_in_sorted_segment(0, self.folder_count, name)
                    .or_else(|| {
                        self.find_exact_name_in_sorted_segment(self.folder_count, len, name)
                    })
            } else {
                self.find_exact_name_in_sorted_segment(0, len, name)
            }
        } else {
            self.visible_indices
                .iter()
                .position(|&idx| self.store.name(idx) == name)
        }
    }

    /// Returns total resident memory footprint in bytes of this view (excluding the shared
    /// [`EntryStore`]).
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.visible_indices.capacity() * std::mem::size_of::<u32>()
            + self
                .sorted_indices
                .as_ref()
                .filter(|all| !Arc::ptr_eq(all, &self.visible_indices))
                .map_or(0, |all| all.capacity() * std::mem::size_of::<u32>())
            + (self.selection.memory_bytes() - std::mem::size_of::<SelectionSet>())
            + self.filter.heap_bytes()
    }

    /// Returns the active [`SortSpec`].
    #[must_use]
    #[inline]
    pub const fn sort_spec(&self) -> SortSpec {
        self.sort_spec
    }

    /// Returns whether hidden entries are currently shown.
    #[must_use]
    #[inline]
    pub const fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    /// Returns a reference to the active [`FilterQuery`].
    #[must_use]
    #[inline]
    pub const fn filter(&self) -> &FilterQuery {
        &self.filter
    }

    /// Returns a reference to the backing [`EntryStore`].
    #[must_use]
    #[inline]
    pub fn store(&self) -> &Arc<EntryStore> {
        &self.store
    }

    fn find_exact_name_in_sorted_segment(
        &self,
        seg_start: usize,
        seg_end: usize,
        target: &str,
    ) -> Option<usize> {
        let seg = &self.visible_indices[seg_start..seg_end];
        let pos = match self.sort_spec.direction {
            SortDirection::Ascending => seg.partition_point(|&idx| {
                natural_cmp(self.store.name(idx), target) == Ordering::Less
            }),
            SortDirection::Descending => seg.partition_point(|&idx| {
                natural_cmp(self.store.name(idx), target) == Ordering::Greater
            }),
        };
        for (offset, &idx) in seg[pos..].iter().enumerate() {
            let candidate = self.store.name(idx);
            if candidate == target {
                return Some(seg_start + pos + offset);
            }
            if natural_cmp(candidate, target) != Ordering::Equal {
                break;
            }
        }
        None
    }

    /// Finds the earliest row in sorted ascending window `lo..hi` whose name starts with `prefix`.
    fn find_prefix_in_sorted_window(&self, lo: usize, hi: usize, prefix: &str) -> Option<usize> {
        if lo >= hi {
            return None;
        }

        let pb = prefix.as_bytes();
        let mut digit_start = pb.len();
        while digit_start > 0 && pb[digit_start - 1].is_ascii_digit() {
            digit_start -= 1;
        }

        // Case 1: `prefix` does not end in an ASCII digit. All matching entries under
        // `natural_cmp` ascending are strictly contiguous starting at `partition_point`.
        if digit_start == pb.len() {
            let slice = &self.visible_indices[lo..hi];
            let pos = slice.partition_point(|&idx| {
                natural_cmp(self.store.name(idx), prefix) == Ordering::Less
            });
            let cand = lo + pos;
            if cand < hi
                && starts_with_ignore_case(self.store.name(self.visible_indices[cand]), prefix)
            {
                return Some(cand);
            }
            return None;
        }

        // Case 2: `prefix` ends in a non-empty ASCII digit run (`head` + `tail_digits`).
        let head = &prefix[..digit_start];
        let tail_digits = &prefix[digit_start..];

        // Narrow to entries starting with `head` (contiguous because `head` does not end in a digit).
        let (head_lo, head_hi) = if head.is_empty() {
            (lo, hi)
        } else {
            let h_lo = lo
                + self.visible_indices[lo..hi].partition_point(|&idx| {
                    natural_cmp(self.store.name(idx), head) == Ordering::Less
                });
            let h_hi = h_lo
                + self.visible_indices[h_lo..hi]
                    .partition_point(|&idx| starts_with_ignore_case(self.store.name(idx), head));
            (h_lo, h_hi)
        };
        if head_lo >= head_hi {
            return None;
        }

        // Narrow to entries whose character immediately following `head` is an ASCII digit.
        let d_lo = head_lo
            + self.visible_indices[head_lo..head_hi].partition_point(|&idx| {
                match first_lower_after_head(self.store.name(idx), head) {
                    None => true,
                    Some(c) => c < '0',
                }
            });
        let d_hi = d_lo
            + self.visible_indices[d_lo..head_hi].partition_point(|&idx| {
                first_lower_after_head(self.store.name(idx), head)
                    .is_some_and(|c| c.is_ascii_digit())
            });
        if d_lo >= d_hi {
            return None;
        }

        // Binary search for the exact `prefix` position inside `[d_lo..d_hi)`.
        let exact_pos = d_lo
            + self.visible_indices[d_lo..d_hi].partition_point(|&idx| {
                natural_cmp(self.store.name(idx), prefix) == Ordering::Less
            });

        let tail_sig = strip_leading_zeros(tail_digits.as_bytes());
        if tail_sig.is_empty() {
            // `tail_digits` is all zeros ("0", "00", ...): any entry before `exact_pos` in
            // `[d_lo..d_hi)` has a strictly longer all-zero digit run, so it starts with `prefix`.
            if d_lo < exact_pos {
                return Some(d_lo);
            }
            if exact_pos < d_hi
                && starts_with_ignore_case(self.store.name(self.visible_indices[exact_pos]), prefix)
            {
                return Some(exact_pos);
            }
            // Non-zero runs with leading zeros (e.g. "01", "02") are interleaved with "1", "2";
            // scan `[exact_pos..d_hi)`.
            return (exact_pos..d_hi).find(|&row| {
                starts_with_ignore_case(self.store.name(self.visible_indices[row]), prefix)
            });
        }

        // `tail_digits` has a non-zero digit: no entry in `[d_lo..exact_pos)` can start with
        // `prefix`. Check `exact_pos` first for direct O(log N) hit (e.g. "file_500000").
        if exact_pos < d_hi
            && starts_with_ignore_case(self.store.name(self.visible_indices[exact_pos]), prefix)
        {
            return Some(exact_pos);
        }

        // Exact digit run not present; probe numeric extension buckets `tail_digits + "0"*m`
        // through `tail_digits + "9"*m` (e.g. "file1" matching "file10" when "file1" is absent).
        let mut search_from = exact_pos;
        if d_hi - search_from <= 16 {
            return (search_from..d_hi).find(|&row| {
                starts_with_ignore_case(self.store.name(self.visible_indices[row]), prefix)
            });
        }

        let max_sig_len =
            digit_run_after_head(self.store.name(self.visible_indices[d_hi - 1]), head)
                .map_or(0, |run| strip_leading_zeros(run.as_bytes()).len());
        if max_sig_len <= tail_sig.len() {
            return None;
        }

        let mut cur_sig_len = tail_sig.len();
        let mut probe_lo = String::from(prefix);
        let mut sig_hi = tail_sig.to_vec();

        while search_from < d_hi {
            if d_hi - search_from <= 16 {
                return (search_from..d_hi).find(|&row| {
                    starts_with_ignore_case(self.store.name(self.visible_indices[row]), prefix)
                });
            }

            let next_sig_len =
                digit_run_after_head(self.store.name(self.visible_indices[search_from]), head)
                    .map_or(0, |run| strip_leading_zeros(run.as_bytes()).len());
            let target_sig_len = (cur_sig_len + 1).max(next_sig_len);
            if target_sig_len > max_sig_len {
                break;
            }

            let delta = target_sig_len - cur_sig_len;
            probe_lo.reserve(delta);
            for _ in 0..delta {
                probe_lo.push('0');
            }
            sig_hi.resize(sig_hi.len() + delta, b'9');
            cur_sig_len = target_sig_len;

            let bucket_lo = search_from
                + self.visible_indices[search_from..d_hi].partition_point(|&idx| {
                    natural_cmp(self.store.name(idx), &probe_lo) == Ordering::Less
                });
            if bucket_lo >= d_hi {
                break;
            }

            let bucket_hi = bucket_lo
                + self.visible_indices[bucket_lo..d_hi].partition_point(|&idx| {
                    digit_run_after_head(self.store.name(idx), head).is_some_and(|run| {
                        compare_sig_value(strip_leading_zeros(run.as_bytes()), &sig_hi)
                            != Ordering::Greater
                    })
                });

            for row in bucket_lo..bucket_hi {
                if starts_with_ignore_case(self.store.name(self.visible_indices[row]), prefix) {
                    return Some(row);
                }
            }
            search_from = bucket_hi;
        }

        None
    }
}

struct LowerChars<'a> {
    chars: std::str::Chars<'a>,
    pending: Option<std::char::ToLowercase>,
}

impl<'a> LowerChars<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            chars: s.chars(),
            pending: None,
        }
    }

    fn next_lower(&mut self) -> Option<char> {
        if let Some(pending) = &mut self.pending {
            if let Some(c) = pending.next() {
                return Some(c);
            }
            self.pending = None;
        }
        let ch = self.chars.next()?;
        if ch.is_ascii() {
            Some(ch.to_ascii_lowercase())
        } else {
            let mut lower = ch.to_lowercase();
            let first = lower.next().unwrap_or(ch);
            self.pending = Some(lower);
            Some(first)
        }
    }

    fn has_pending(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.clone().next().is_some())
    }

    fn rest(&self) -> &'a str {
        self.chars.as_str()
    }
}

#[inline]
fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    if text.is_ascii() && prefix.is_ascii() {
        let tb = text.as_bytes();
        let pb = prefix.as_bytes();
        return tb.len() >= pb.len() && tb[..pb.len()].eq_ignore_ascii_case(pb);
    }

    let mut ts = LowerChars::new(text);
    let mut ps = LowerChars::new(prefix);
    while let Some(pc) = ps.next_lower() {
        if ts.next_lower() != Some(pc) {
            return false;
        }
    }
    true
}

#[inline]
fn first_lower_after_head(text: &str, head: &str) -> Option<char> {
    if head.is_empty() {
        return LowerChars::new(text).next_lower();
    }
    if text.is_ascii() && head.is_ascii() {
        return text
            .as_bytes()
            .get(head.len())
            .map(|&b| char::from(b.to_ascii_lowercase()));
    }
    let mut ts = LowerChars::new(text);
    let mut hs = LowerChars::new(head);
    while let Some(hc) = hs.next_lower() {
        if ts.next_lower() != Some(hc) {
            return None;
        }
    }
    ts.next_lower()
}

fn digit_run_after_head<'a>(text: &'a str, head: &str) -> Option<&'a str> {
    let rest = if head.is_empty() {
        text
    } else if text.is_ascii() && head.is_ascii() {
        text.get(head.len()..)?
    } else {
        let mut ts = LowerChars::new(text);
        let mut hs = LowerChars::new(head);
        while let Some(hc) = hs.next_lower() {
            if ts.next_lower() != Some(hc) {
                return None;
            }
        }
        if ts.has_pending() {
            return None;
        }
        ts.rest()
    };

    let bytes = rest.as_bytes();
    let mut end = 0usize;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == 0 {
        None
    } else {
        Some(&rest[..end])
    }
}

#[inline]
fn strip_leading_zeros(digits: &[u8]) -> &[u8] {
    let first_nonzero = digits
        .iter()
        .position(|&b| b != b'0')
        .unwrap_or(digits.len());
    &digits[first_nonzero..]
}

#[inline]
fn compare_sig_value(a: &[u8], b: &[u8]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::model::{FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN};
    use crate::sort::{SortColumn, SortDirection};

    fn starts_with_ci_ref(name: &str, prefix: &str) -> bool {
        let nl = name.to_lowercase();
        let pl = prefix.to_lowercase();
        nl.starts_with(&pl)
    }

    fn naive_find_prefix(view: &DirectoryView, prefix: &str, start_row: usize) -> Option<usize> {
        let len = view.visible_len();
        if prefix.is_empty() || len == 0 {
            return None;
        }
        let start = if start_row >= len { 0 } else { start_row };
        (start..len)
            .chain(0..start)
            .find(|&row| starts_with_ci_ref(view.visible_entry(row).unwrap().name, prefix))
    }

    #[test]
    fn test_directory_view_preserves_focus_across_sort_and_delete() {
        let mut store = EntryStore::new();
        for &name in &[
            "echo.txt",
            "alpha.txt",
            "foxtrot.txt",
            "charlie.txt",
            "delta.txt",
        ] {
            store.push(name, 100, 1000, 1000, FILE_ATTRIBUTE_ARCHIVE);
        }

        let mut view = DirectoryView::new(Arc::new(store));
        assert_eq!(view.visible_len(), 5);
        // Ascending: alpha(0), charlie(1), delta(2), echo(3), foxtrot(4).
        let charlie_row = view.row_of_name("charlie.txt").expect("charlie present");
        assert_eq!(charlie_row, 1);

        view.selection_mut().select_only(charlie_row);
        assert_eq!(view.selection().caret(), Some(1));
        assert_eq!(view.focused_name(), Some("charlie.txt"));

        // Reverse sort order -> foxtrot(0), echo(1), delta(2), charlie(3), alpha(4).
        view.set_sort(SortSpec {
            column: SortColumn::Name,
            direction: SortDirection::Descending,
            folders_first: true,
        });
        assert_eq!(view.selection().caret(), Some(3));
        assert_eq!(view.focused_name(), Some("charlie.txt"));

        // Rebuild store without "charlie.txt" (4 entries remaining).
        // Descending: foxtrot(0), echo(1), delta(2), alpha(3).
        let mut without_charlie = EntryStore::new();
        for &name in &["alpha.txt", "delta.txt", "echo.txt", "foxtrot.txt"] {
            without_charlie.push(name, 100, 1000, 1000, FILE_ATTRIBUTE_ARCHIVE);
        }
        view.set_store(Arc::new(without_charlie));
        assert_eq!(view.visible_len(), 4);
        assert_eq!(view.selection().caret(), Some(3));
        assert_eq!(view.focused_name(), Some("alpha.txt"));

        // Now delete the focused last row ("alpha.txt", row 3 -> 3 entries remaining: 0..=2).
        // Caret must clamp cleanly from 3 to 2 ("delta.txt").
        let mut without_alpha = EntryStore::new();
        for &name in &["delta.txt", "echo.txt", "foxtrot.txt"] {
            without_alpha.push(name, 100, 1000, 1000, FILE_ATTRIBUTE_ARCHIVE);
        }
        view.set_store(Arc::new(without_alpha));
        assert_eq!(view.visible_len(), 3);
        assert_eq!(view.selection().caret(), Some(2));
        assert_eq!(view.focused_name(), Some("delta.txt"));

        // Rebuild with an empty store: caret must become None.
        view.set_store(Arc::new(EntryStore::new()));
        assert_eq!(view.visible_len(), 0);
        assert_eq!(view.selection().caret(), None);
        assert_eq!(view.focused_name(), None);
    }

    #[test]
    fn test_find_prefix_binary_and_linear() {
        let mut store = EntryStore::new();
        // Folders + tricky natural-order files (leading zeros, gaps, multi-digit, Unicode).
        let dirs = ["dir10", "dir2", "dir_alpha", "file_dir"];
        for (i, &d) in dirs.iter().enumerate() {
            store.push(d, 0, i as u64, 0, FILE_ATTRIBUTE_DIRECTORY);
        }
        let files = [
            ("!zero.txt", 1),
            ("00.txt", 2),
            ("0.txt", 3),
            ("01.txt", 4),
            ("2.txt", 6),
            ("5.txt", 7),
            ("10.txt", 8),
            ("50.txt", 9),
            ("file", 10),
            ("file!bang", 20),
            ("File.txt", 25),
            ("file.txt", 26),
            ("file00.txt", 30),
            ("file0.txt", 40),
            ("file001.txt", 50),
            ("file01.txt", 60),
            ("file02.txt", 70),
            ("file2.txt", 80),
            ("file3.txt", 90),
            ("file4.txt", 91),
            ("file5.txt", 92),
            ("file6.txt", 93),
            ("file7.txt", 94),
            ("file8.txt", 95),
            ("file9.txt", 96),
            ("file010.txt", 100),
            ("file10.txt", 110),
            ("file11.txt", 120),
            ("file020.txt", 130),
            ("file20.txt", 140),
            ("file30.txt", 141),
            ("file40.txt", 142),
            ("file50.txt", 143),
            ("file60.txt", 144),
            ("file70.txt", 145),
            ("file80.txt", 146),
            ("file90.txt", 147),
            ("file100.txt", 150),
            ("file200.txt", 160),
            ("file300.txt", 161),
            ("file400.txt", 162),
            ("file500.txt", 163),
            ("file_50000.txt", 170),
            ("file_500000.txt", 180),
            ("file_500001.txt", 190),
            ("file_alpha.txt", 200),
            ("readme.md", 5),
            ("İ2.txt", 205),
            ("i\u{307}10.txt", 206),
            ("Äpfel2.txt", 210),
            ("äpfel10.txt", 220),
            ("दस्तावेज़1.txt", 230),
            ("दस्तावेज़10.txt", 240),
            ("🚀2.png", 250),
            ("🚀10.png", 260),
        ];
        for &(name, size) in &files {
            store.push(name, size, 1000, 1000, FILE_ATTRIBUTE_ARCHIVE);
        }
        // Huge-digit filename to verify digit-bucket skipping avoids quadratic work.
        let huge_digit_name = format!("file1{}.txt", "0".repeat(2000));
        store.push(&huge_digit_name, 300, 1000, 1000, FILE_ATTRIBUTE_ARCHIVE);

        let store = Arc::new(store);
        let probes = [
            "",
            "0",
            "00",
            "01",
            "1", // "1.txt" intentionally absent; must hit "10.txt"!
            "5",
            "10",
            "d",
            "dir",
            "dir1",
            "dir2",
            "dir10",
            "file",
            "file!",
            "file0",
            "file00",
            "file001",
            "file01",
            "file02",
            "file1", // "file1.txt" intentionally absent; must hit "file10.txt"!
            "file2",
            "file10",
            "file20",
            "file99", // absent; must skip smoothly across huge-digit entry and return None
            "file100",
            "file_",
            "file_5",
            "file_50000",
            "file_500000",
            "file_500000.",
            "FILE_ALPHA",
            "rea",
            "zzz",
            "i",
            "İ",
            "i\u{307}1",
            "äpfel",
            "ÄPFEL1",
            "äpfel2",
            "दस्तावेज़",
            "दस्तावेज़1",
            "🚀1",
            "🚀2",
        ];

        // 1. Binary path: Name Ascending, both folders_first = true and folders_first = false.
        for folders_first in [true, false] {
            let mut view = DirectoryView::new(Arc::clone(&store));
            view.set_sort(SortSpec {
                column: SortColumn::Name,
                direction: SortDirection::Ascending,
                folders_first,
            });
            let len = view.visible_len();
            for &prefix in &probes {
                for start_row in 0..=len {
                    let expected = naive_find_prefix(&view, prefix, start_row);
                    let actual = view.find_prefix(prefix, start_row);
                    assert_eq!(
                        actual, expected,
                        "binary find_prefix mismatch for folders_first={folders_first}, prefix={prefix:?}, start_row={start_row}"
                    );
                }
            }
            // Specific sanity check: "file1" skips missing "file1.txt" and hits "file10.txt".
            let hit = view
                .find_prefix("file1", 0)
                .expect("file1 must match file10.txt");
            assert_eq!(view.visible_entry(hit).unwrap().name, "file10.txt");
        }

        // 2. Linear wrap-around path: sorted by Size ascending (and Name descending).
        let mut view = DirectoryView::new(Arc::clone(&store));
        // Verify exact-case `row_of_name` disambiguation for equal natural_cmp keys.
        for direction in [SortDirection::Ascending, SortDirection::Descending] {
            view.set_sort(SortSpec {
                column: SortColumn::Name,
                direction,
                folders_first: true,
            });
            let upper_row = view.row_of_name("File.txt").expect("File.txt present");
            let lower_row = view.row_of_name("file.txt").expect("file.txt present");
            assert_ne!(upper_row, lower_row);
            assert_eq!(view.visible_entry(upper_row).unwrap().name, "File.txt");
            assert_eq!(view.visible_entry(lower_row).unwrap().name, "file.txt");
        }

        view.set_sort(SortSpec {
            column: SortColumn::Size,
            direction: SortDirection::Ascending,
            folders_first: true,
        });
        let readme_row = view.row_of_name("readme.md").expect("readme.md present");
        assert_eq!(readme_row, 8);
        // Starting after `readme_row` must wrap around and still find "readme.md".
        assert_eq!(view.find_prefix("REA", readme_row + 5), Some(readme_row));
        assert_eq!(view.find_prefix("rea", readme_row), Some(readme_row));
        assert_eq!(view.find_prefix("nonexistent", 0), None);
        assert_eq!(view.find_prefix("", 0), None);

        let len = view.visible_len();
        for &prefix in &probes {
            for start_row in [0, 1, 4, len / 2, len - 1, len] {
                assert_eq!(
                    view.find_prefix(prefix, start_row),
                    naive_find_prefix(&view, prefix, start_row),
                    "linear find_prefix mismatch for prefix={prefix:?}, start_row={start_row}"
                );
            }
        }
    }

    #[test]
    fn test_directory_view_hidden_filter_and_accessors() {
        let mut store = EntryStore::new();
        let i_vis = store.push("visible.rs", 2048, 200, 100, FILE_ATTRIBUTE_ARCHIVE);
        let i_hid = store.push(
            ".secret.rs",
            4096,
            300,
            100,
            FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_HIDDEN,
        );
        let i_dir = store.push("src", 0, 100, 100, FILE_ATTRIBUTE_DIRECTORY);

        let mut view = DirectoryView::new(Arc::new(store));
        assert!(!view.show_hidden());
        assert_eq!(view.visible_len(), 2);
        assert_eq!(view.entry_index_at_row(0), Some(i_dir));
        assert_eq!(view.entry_index_at_row(1), Some(i_vis));
        assert_eq!(view.entry_index_at_row(2), None);
        assert_eq!(view.row_of_name(".secret.rs"), None);

        view.set_show_hidden(true);
        assert!(view.show_hidden());
        assert_eq!(view.visible_len(), 3);
        let hid_row = view.row_of_name(".secret.rs").expect("hidden now visible");
        assert_eq!(view.entry_index_at_row(hid_row), Some(i_hid));

        // Focus hidden entry, then hide hidden entries -> focus clamps cleanly.
        view.selection_mut().set_caret(Some(hid_row));
        view.set_show_hidden(false);
        assert_eq!(view.visible_len(), 2);
        assert!(view.selection().caret().is_some_and(|r| r < 2));

        // Filter query narrows view.
        view.set_filter(FilterQuery::parse("ext:rs >1KB"));
        assert_eq!(view.visible_len(), 1);
        assert_eq!(view.visible_entry(0).unwrap().name, "visible.rs");
        assert!(view.memory_bytes() >= std::mem::size_of::<DirectoryView>());
    }

    #[test]
    fn filtering_reuses_the_sorted_order_and_replacing_the_store_invalidates_it() {
        let mut store = EntryStore::new();
        for name in ["12.txt", "2.txt", "1.pdf"] {
            store.push(name, 1, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        }
        let mut view = DirectoryView::new(Arc::new(store));
        let ordered = Arc::clone(&view.visible_indices);
        let mut other = view.clone();
        view.set_filter(FilterQuery::parse("ext:txt"));
        assert_eq!(view.visible_entry(0).unwrap().name, "2.txt");
        assert_eq!(other.visible_len(), 3);
        view.set_filter(FilterQuery::default());
        assert!(Arc::ptr_eq(&view.visible_indices, &ordered));
        other.configure(
            false,
            SortSpec {
                direction: SortDirection::Descending,
                ..Default::default()
            },
            FilterQuery::parse("ext:txt"),
        );
        assert_eq!(other.visible_entry(0).unwrap().name, "12.txt");
        assert_eq!(view.visible_entry(0).unwrap().name, "1.pdf");
        view.set_store(Arc::new(EntryStore::new()));
        assert_eq!(view.visible_len(), 0);
    }

    #[test]
    fn replace_store_and_configure_applies_all_options_in_one_pass() {
        let mut store = EntryStore::new();
        store.push("hidden.txt", 10, 0, 0, FILE_ATTRIBUTE_HIDDEN);
        store.push("alpha.txt", 10, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        store.push("zeta.txt", 10, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        store.push("skip.log", 10, 0, 0, FILE_ATTRIBUTE_ARCHIVE);

        let mut view = DirectoryView::new(Arc::new(EntryStore::new()));
        view.replace_store_and_configure(
            Arc::new(store),
            true,
            SortSpec {
                direction: SortDirection::Descending,
                ..Default::default()
            },
            FilterQuery::parse("ext:txt"),
        );
        let names: Vec<_> = (0..view.visible_len())
            .filter_map(|i| view.visible_entry(i).map(|e| e.name.to_owned()))
            .collect();
        assert_eq!(names, vec!["zeta.txt", "hidden.txt", "alpha.txt"]);
    }
}
