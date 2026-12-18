//! Compact `Vec<u64>` bitset selection state with O(1) count and anchor/caret tracking.

use std::iter::FusedIterator;

/// Bitset-backed selection state for up to millions of virtual rows (~125 KB per 1M items).
///
/// Maintains an exact `selected_count` in O(1), enforces zeroed padding bits above `len`,
/// and supports O(N/64) bulk operations (`select_all`, `clear`, `invert`, `select_range`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectionSet {
    bits: Vec<u64>,
    len: usize,
    selected_count: usize,
    caret: Option<usize>,
    anchor: Option<usize>,
}

impl SelectionSet {
    /// Creates an empty selection state for `len` rows.
    #[must_use]
    pub fn new(len: usize) -> Self {
        Self {
            bits: vec![0u64; len.div_ceil(64)],
            len,
            selected_count: 0,
            caret: None,
            anchor: None,
        }
    }

    /// Resizes the selection domain to `new_len`, clearing any bits, caret, or anchor
    /// that fall outside `0..new_len`.
    pub fn resize(&mut self, new_len: usize) {
        if new_len == self.len {
            return;
        }
        let new_words = new_len.div_ceil(64);
        if new_len > self.len {
            self.bits.resize(new_words, 0);
        } else {
            for &word in &self.bits[new_words..] {
                self.selected_count -= word.count_ones() as usize;
            }
            self.bits.truncate(new_words);
            if let Some(last) = self.bits.last_mut() {
                let mask = tail_mask(new_len);
                let dropped = *last & !mask;
                self.selected_count -= dropped.count_ones() as usize;
                *last &= mask;
            }
            self.caret = self.caret.filter(|&c| c < new_len);
            self.anchor = self.anchor.filter(|&a| a < new_len);
        }
        self.len = new_len;
    }

    /// Returns the total number of rows tracked by this selection set.
    #[must_use]
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if `self.len() == 0`.
    #[must_use]
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the number of currently selected rows in O(1).
    #[must_use]
    #[inline]
    pub const fn selected_count(&self) -> usize {
        self.selected_count
    }

    /// Returns `true` if `idx` is in bounds and selected.
    #[must_use]
    #[inline]
    pub fn is_selected(&self, idx: usize) -> bool {
        if idx >= self.len {
            return false;
        }
        (self.bits[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    /// Sets or clears the selection state of row `idx` (no-op if out of bounds).
    #[inline]
    pub fn set(&mut self, idx: usize, selected: bool) {
        if idx >= self.len {
            return;
        }
        let word = &mut self.bits[idx >> 6];
        let bit = 1u64 << (idx & 63);
        let was_set = (*word & bit) != 0;
        if selected && !was_set {
            *word |= bit;
            self.selected_count += 1;
        } else if !selected && was_set {
            *word &= !bit;
            self.selected_count -= 1;
        }
    }

    /// Toggles the selection state of row `idx` (no-op if out of bounds).
    #[inline]
    pub fn toggle(&mut self, idx: usize) {
        if idx >= self.len {
            return;
        }
        let word = &mut self.bits[idx >> 6];
        let bit = 1u64 << (idx & 63);
        if (*word & bit) != 0 {
            *word &= !bit;
            self.selected_count -= 1;
        } else {
            *word |= bit;
            self.selected_count += 1;
        }
    }

    /// Clears all other selections and selects only `idx`, updating caret and anchor to `idx`.
    pub fn select_only(&mut self, idx: usize) {
        self.clear();
        if idx < self.len {
            self.set(idx, true);
            self.caret = Some(idx);
            self.anchor = Some(idx);
        }
    }

    /// Selects the inclusive range between `a` and `b` (in either order).
    ///
    /// When `clear_others` is `true`, existing selections outside the range are cleared first.
    /// Out-of-bounds upper endpoints are clamped to `self.len() - 1`.
    pub fn select_range(&mut self, a: usize, b: usize, clear_others: bool) {
        if clear_others {
            self.clear();
        }
        if self.len == 0 {
            return;
        }
        let start = a.min(b);
        if start >= self.len {
            return;
        }
        let end = a.max(b).min(self.len - 1);

        let first_word = start >> 6;
        let last_word = end >> 6;
        let start_bit = start & 63;
        let end_bit = end & 63;

        let first_mask = u64::MAX << start_bit;
        let last_mask = u64::MAX >> (63 - end_bit);

        if first_word == last_word {
            let mask = first_mask & last_mask;
            let word = &mut self.bits[first_word];
            let newly_set = (!*word) & mask;
            *word |= mask;
            self.selected_count += newly_set.count_ones() as usize;
        } else {
            let first = &mut self.bits[first_word];
            self.selected_count += ((!*first) & first_mask).count_ones() as usize;
            *first |= first_mask;

            for word in &mut self.bits[(first_word + 1)..last_word] {
                let prev = *word;
                if prev != u64::MAX {
                    self.selected_count += (!prev).count_ones() as usize;
                    *word = u64::MAX;
                }
            }

            let last = &mut self.bits[last_word];
            self.selected_count += ((!*last) & last_mask).count_ones() as usize;
            *last |= last_mask;
        }
    }

    /// Selects every row in `0..self.len()` in O(N/64) time.
    pub fn select_all(&mut self) {
        if self.len == 0 {
            return;
        }
        self.bits.fill(u64::MAX);
        if let Some(last) = self.bits.last_mut() {
            *last &= tail_mask(self.len);
        }
        self.selected_count = self.len;
    }

    /// Clears all selected rows in O(N/64) time (O(1) if already empty).
    pub fn clear(&mut self) {
        if self.selected_count > 0 {
            self.bits.fill(0);
            self.selected_count = 0;
        }
    }

    /// Inverts selection state for every row in `0..self.len()` in O(N/64) time.
    pub fn invert(&mut self) {
        if self.len == 0 {
            return;
        }
        for word in &mut self.bits {
            *word = !*word;
        }
        if let Some(last) = self.bits.last_mut() {
            *last &= tail_mask(self.len);
        }
        self.selected_count = self.len - self.selected_count;
    }

    /// Returns the currently focused (caret) row index, if any.
    #[must_use]
    #[inline]
    pub const fn caret(&self) -> Option<usize> {
        self.caret
    }

    /// Sets the caret row index (values `>= self.len()` normalize to `None`).
    #[inline]
    pub fn set_caret(&mut self, caret: Option<usize>) {
        self.caret = caret.filter(|&c| c < self.len);
    }

    /// Returns the Shift-selection anchor row index, if any.
    #[must_use]
    #[inline]
    pub const fn anchor(&self) -> Option<usize> {
        self.anchor
    }

    /// Sets the Shift-selection anchor row index (values `>= self.len()` normalize to `None`).
    #[inline]
    pub fn set_anchor(&mut self, anchor: Option<usize>) {
        self.anchor = anchor.filter(|&a| a < self.len);
    }

    /// Returns an iterator yielding all selected row indices in ascending order.
    #[must_use]
    pub fn selected_indices(&self) -> SelectedIndices<'_> {
        SelectedIndices {
            bits: &self.bits,
            word_idx: 0,
            current_word: 0,
            remaining: self.selected_count,
        }
    }

    /// Returns total resident memory footprint in bytes (struct + bitset buffer capacity).
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.bits.capacity() * std::mem::size_of::<u64>()
    }
}

/// Iterator over selected row indices in a [`SelectionSet`].
#[derive(Debug, Clone)]
pub struct SelectedIndices<'a> {
    bits: &'a [u64],
    word_idx: usize,
    current_word: u64,
    remaining: usize,
}

impl Iterator for SelectedIndices<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while self.current_word == 0 {
            if self.word_idx >= self.bits.len() {
                return None;
            }
            self.current_word = self.bits[self.word_idx];
            self.word_idx += 1;
        }
        let tz = self.current_word.trailing_zeros() as usize;
        self.current_word &= self.current_word - 1;
        self.remaining -= 1;
        Some(((self.word_idx - 1) << 6) + tz)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for SelectedIndices<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.remaining
    }
}

impl FusedIterator for SelectedIndices<'_> {}

#[inline]
const fn tail_mask(len: usize) -> u64 {
    let rem = len & 63;
    if rem == 0 {
        u64::MAX
    } else {
        (1u64 << rem) - 1
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn test_selection_set_1m_bulk_ops() {
        let mut sel = SelectionSet::new(1_000_000);
        assert_eq!(sel.len(), 1_000_000);
        assert_eq!(sel.selected_count(), 0);

        let start = Instant::now();
        sel.select_all();
        let elapsed = start.elapsed();
        assert_eq!(sel.selected_count(), 1_000_000);
        assert!(
            elapsed.as_millis() < 5,
            "select_all on 1M items took {:?}, budget is < 5 ms",
            elapsed
        );
        assert!(sel.is_selected(0));
        assert!(sel.is_selected(500_000));
        assert!(sel.is_selected(999_999));

        sel.toggle(500_000);
        assert_eq!(sel.selected_count(), 999_999);
        assert!(!sel.is_selected(500_000));

        sel.invert();
        assert_eq!(sel.selected_count(), 1);
        let selected: Vec<usize> = sel.selected_indices().collect();
        assert_eq!(selected, vec![500_000]);

        sel.select_range(10, 20, true);
        assert_eq!(sel.selected_count(), 11);
        let range_selected: Vec<usize> = sel.selected_indices().collect();
        assert_eq!(range_selected, (10..=20).collect::<Vec<_>>());
    }

    #[test]
    fn test_selection_set_edge_cases_and_resize() {
        for &n in &[0usize, 1, 63, 64, 65, 130] {
            let mut sel = SelectionSet::new(n);
            sel.select_all();
            assert_eq!(sel.selected_count(), n);
            assert_eq!(sel.selected_indices().count(), n);

            sel.invert();
            assert_eq!(sel.selected_count(), 0);
            assert_eq!(sel.selected_indices().count(), 0);

            sel.invert();
            assert_eq!(sel.selected_count(), n);
            assert_eq!(
                sel.selected_indices().collect::<Vec<_>>(),
                (0..n).collect::<Vec<_>>()
            );
        }

        let mut sel = SelectionSet::new(130);
        sel.select_only(70);
        assert_eq!(sel.selected_count(), 1);
        assert!(sel.is_selected(70));
        assert_eq!(sel.caret(), Some(70));
        assert_eq!(sel.anchor(), Some(70));

        // Reverse range without clearing others, overlapping existing selection.
        sel.select_range(75, 60, false);
        assert_eq!(sel.selected_count(), 16);
        assert_eq!(
            sel.selected_indices().collect::<Vec<_>>(),
            (60..=75).collect::<Vec<_>>()
        );

        // Set idempotency and out-of-bounds no-ops.
        sel.set(70, true);
        assert_eq!(sel.selected_count(), 16);
        sel.set(999, true);
        sel.toggle(999);
        assert!(!sel.is_selected(999));
        assert_eq!(sel.selected_count(), 16);

        // Shrink below selected range and caret/anchor.
        sel.set_caret(Some(72));
        sel.set_anchor(Some(60));
        sel.resize(65);
        assert_eq!(sel.len(), 65);
        assert_eq!(sel.selected_count(), 5);
        assert_eq!(
            sel.selected_indices().collect::<Vec<_>>(),
            (60..=64).collect::<Vec<_>>()
        );
        assert_eq!(sel.caret(), None);
        assert_eq!(sel.anchor(), Some(60));

        // Grow back: trailing bits must remain clear.
        sel.resize(130);
        assert_eq!(sel.selected_count(), 5);
        assert!(!sel.is_selected(65));
        assert!(!sel.is_selected(70));

        sel.clear();
        assert_eq!(sel.selected_count(), 0);
    }

    #[test]
    fn test_selection_set_multiword_range_middle_loop() {
        // 300 rows = 5 u64 words (words 0..=4).
        let mut sel = SelectionSet::new(300);

        // Pre-select bits outside range (word 0 and word 3), partial bits in word 1
        // (64..=127), and all 64 bits in word 2 (128..=191) to exercise both branches
        // of the middle-word loop (`prev != u64::MAX` and `prev == u64::MAX`).
        sel.set(5, true);
        sel.set(64, true);
        sel.set(100, true);
        sel.set(127, true);
        sel.select_range(128, 191, false);
        sel.set(250, true);
        assert_eq!(sel.selected_count(), 1 + 3 + 64 + 1);

        // Spans word 0 (10..=63), word 1 (64..=127, partially set), word 2 (128..=191,
        // already full), and word 3 (192..=200).
        sel.select_range(10, 200, false);
        assert_eq!(sel.selected_count(), 1 + 191 + 1);

        let mut expected = vec![5usize];
        expected.extend(10..=200);
        expected.push(250);
        assert_eq!(sel.selected_indices().collect::<Vec<_>>(), expected);
        assert!(!sel.is_selected(9));
        assert!(sel.is_selected(10));
        assert!(sel.is_selected(100));
        assert!(sel.is_selected(150));
        assert!(sel.is_selected(200));
        assert!(!sel.is_selected(201));

        // Reverse 5-word range with clear_others = true (words 0..=4).
        sel.select_range(260, 10, true);
        assert_eq!(sel.selected_count(), 251);
        assert_eq!(
            sel.selected_indices().collect::<Vec<_>>(),
            (10..=260).collect::<Vec<_>>()
        );
        assert!(!sel.is_selected(5));
        assert!(!sel.is_selected(261));
    }
}
