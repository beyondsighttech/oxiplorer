//! Windows-compatible natural sorting and multi-column entry comparison.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::model::EntryStore;

/// Column by which directory entries can be sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SortColumn {
    /// Entry filename (natural order).
    #[default]
    Name,
    /// Last-modified `FILETIME`.
    Modified,
    /// File type / extension.
    Type,
    /// File size in bytes.
    Size,
    /// Raw Win32 file attributes.
    Attributes,
}

/// Sort direction for a [`SortSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SortDirection {
    /// Smallest / A-to-Z first.
    #[default]
    Ascending,
    /// Largest / Z-to-A first.
    Descending,
}

/// Complete sorting specification for a directory view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortSpec {
    /// Primary column to compare.
    pub column: SortColumn,
    /// Ascending or descending order.
    pub direction: SortDirection,
    /// When `true`, directories always appear before files regardless of direction.
    pub folders_first: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        Self {
            column: SortColumn::Name,
            direction: SortDirection::Ascending,
            folders_first: true,
        }
    }
}

/// Compares two strings using Windows-compatible natural numeric order with case-insensitive
/// matching.
///
/// Uses a zero-allocation ASCII fast path and falls back to full Unicode lowercase streaming
/// only when a non-ASCII byte is encountered. Digit runs are compared by significant length
/// and digit sequence so arbitrarily large integers never overflow. Equal numeric runs with
/// different leading-zero counts order the longer run first (e.g. `"001" < "01" < "1"`),
/// matching Windows `StrCmpLogicalW`.
#[must_use]
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = 0usize;
    let mut j = 0usize;

    while i < ab.len() && j < bb.len() {
        let ca = ab[i];
        let cb = bb[j];

        // Because every prior step consumed only ASCII bytes (< 0x80), both `i` and `j`
        // are guaranteed to be valid UTF-8 char boundaries when we enter Unicode fallback.
        if ca >= 0x80 || cb >= 0x80 {
            return natural_cmp_unicode(&a[i..], &b[j..]);
        }

        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let i_end = scan_digit_run(ab, i);
            let j_end = scan_digit_run(bb, j);
            let ord = compare_digit_slices(&ab[i..i_end], &bb[j..j_end]);
            if ord != Ordering::Equal {
                return ord;
            }
            i = i_end;
            j = j_end;
        } else {
            let la = ca.to_ascii_lowercase();
            let lb = cb.to_ascii_lowercase();
            if la != lb {
                return la.cmp(&lb);
            }
            i += 1;
            j += 1;
        }
    }

    ab.len().saturating_sub(i).cmp(&bb.len().saturating_sub(j))
}

/// Compares two entries in `store` according to `spec`.
///
/// Produces a deterministic strict total order over valid indices in `store`, using natural
/// filename order, raw UTF-8 byte order, and store index as tie-breakers so parallel
/// unstable sorts produce reproducible results.
#[must_use]
pub fn compare_entries(store: &EntryStore, a: u32, b: u32, spec: SortSpec) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }

    let meta_a = store.meta(a);
    let meta_b = store.meta(b);

    if spec.folders_first {
        match (meta_a.is_dir(), meta_b.is_dir()) {
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
    }

    let primary = match spec.column {
        SortColumn::Name => natural_cmp(store.name(a), store.name(b)),
        SortColumn::Modified => meta_a.modified_ft.cmp(&meta_b.modified_ft),
        SortColumn::Size => {
            let size_a = if meta_a.is_dir() { 0 } else { meta_a.size };
            let size_b = if meta_b.is_dir() { 0 } else { meta_b.size };
            size_a.cmp(&size_b)
        }
        SortColumn::Type => (!meta_a.is_dir())
            .cmp(&(!meta_b.is_dir()))
            .then_with(|| natural_cmp(store.ext(a), store.ext(b))),
        SortColumn::Attributes => meta_a.attributes.cmp(&meta_b.attributes),
    };

    let directed = match spec.direction {
        SortDirection::Ascending => primary,
        SortDirection::Descending => primary.reverse(),
    };

    if directed != Ordering::Equal {
        return directed;
    }

    let name_tie = if spec.column == SortColumn::Name {
        Ordering::Equal
    } else {
        natural_cmp(store.name(a), store.name(b))
    };

    name_tie
        .then_with(|| store.name(a).cmp(store.name(b)))
        .then_with(|| a.cmp(&b))
}

#[inline]
fn scan_digit_run(bytes: &[u8], start: usize) -> usize {
    let mut end = start + 1;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    end
}

/// Compares two non-empty ASCII decimal digit runs without integer overflow.
///
/// 1. Numeric value (significant digit count after stripping leading `'0'`s, then lexicographic
///    significant digits).
/// 2. Equal numeric values order more leading zeros first (`"001" < "01" < "1"`, `"00" < "0"`).
#[inline]
fn compare_digit_slices(da: &[u8], db: &[u8]) -> Ordering {
    let sa = strip_leading_zeros(da);
    let sb = strip_leading_zeros(db);

    sa.len()
        .cmp(&sb.len())
        .then_with(|| sa.cmp(sb))
        .then_with(|| db.len().cmp(&da.len()))
}

#[inline]
fn strip_leading_zeros(digits: &[u8]) -> &[u8] {
    let first_nonzero = digits
        .iter()
        .position(|&b| b != b'0')
        .unwrap_or(digits.len());
    &digits[first_nonzero..]
}

#[derive(Debug, Clone, Copy)]
enum Token<'a> {
    Digits(&'a [u8]),
    Char(char),
}

struct LowerStream<'a> {
    rest: &'a str,
    pending: Option<std::char::ToLowercase>,
}

impl<'a> LowerStream<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            rest: s,
            pending: None,
        }
    }

    fn next_token(&mut self) -> Option<Token<'a>> {
        if let Some(pending) = &mut self.pending {
            if let Some(c) = pending.next() {
                return Some(Token::Char(c));
            }
            self.pending = None;
        }

        let bytes = self.rest.as_bytes();
        let &first = bytes.first()?;
        if first.is_ascii_digit() {
            let end = scan_digit_run(bytes, 0);
            let run = &bytes[..end];
            self.rest = &self.rest[end..];
            return Some(Token::Digits(run));
        }

        let mut chars = self.rest.chars();
        let ch = chars.next()?;
        self.rest = chars.as_str();
        if ch.is_ascii() {
            Some(Token::Char(ch.to_ascii_lowercase()))
        } else {
            let mut lower = ch.to_lowercase();
            let first_lower = lower.next().unwrap_or(ch);
            self.pending = Some(lower);
            Some(Token::Char(first_lower))
        }
    }
}

fn natural_cmp_unicode(a: &str, b: &str) -> Ordering {
    let mut sa = LowerStream::new(a);
    let mut sb = LowerStream::new(b);

    loop {
        match (sa.next_token(), sb.next_token()) {
            (Some(ta), Some(tb)) => {
                let ord = match (ta, tb) {
                    (Token::Digits(da), Token::Digits(db)) => compare_digit_slices(da, db),
                    (Token::Char(ca), Token::Char(cb)) => ca.cmp(&cb),
                    (Token::Digits(_), Token::Char(cb)) => {
                        if cb < '0' {
                            Ordering::Greater
                        } else {
                            Ordering::Less
                        }
                    }
                    (Token::Char(ca), Token::Digits(_)) => {
                        if ca < '0' {
                            Ordering::Less
                        } else {
                            Ordering::Greater
                        }
                    }
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use super::*;
    use crate::model::{
        EntryStore, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    };

    #[test]
    fn test_natural_cmp_parity() {
        let mut names = vec![
            "file100.txt",
            "file2.txt",
            "File11.txt",
            "file10.txt",
            "file1.txt",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec![
                "file1.txt",
                "file2.txt",
                "file10.txt",
                "File11.txt",
                "file100.txt",
            ]
        );

        // Leading zeros: same numeric value orders longer digit run (more leading zeros) first,
        // matching Windows StrCmpLogicalW.
        assert_eq!(natural_cmp("001", "1"), Ordering::Less);
        assert_eq!(natural_cmp("001", "01"), Ordering::Less);
        assert_eq!(natural_cmp("01", "1"), Ordering::Less);
        assert_eq!(natural_cmp("00", "0"), Ordering::Less);
        assert_eq!(natural_cmp("002", "1"), Ordering::Greater);
        assert_eq!(natural_cmp("File1.txt", "file1.txt"), Ordering::Equal);

        // Folders first when folders_first == true (both Ascending and Descending).
        let mut store = EntryStore::new();
        let f_alpha = store.push("alpha.txt", 10, 100, 100, FILE_ATTRIBUTE_ARCHIVE);
        let d_zeta = store.push("zeta", 0, 50, 50, FILE_ATTRIBUTE_DIRECTORY);
        let d_beta = store.push("beta", 0, 200, 200, FILE_ATTRIBUTE_DIRECTORY);
        let f_omega = store.push("omega.txt", 20, 300, 300, FILE_ATTRIBUTE_ARCHIVE);

        let asc_folders = SortSpec {
            column: SortColumn::Name,
            direction: SortDirection::Ascending,
            folders_first: true,
        };
        let mut indices = vec![f_omega, f_alpha, d_zeta, d_beta];
        indices.sort_by(|&a, &b| compare_entries(&store, a, b, asc_folders));
        assert_eq!(indices, vec![d_beta, d_zeta, f_alpha, f_omega]);

        let desc_folders = SortSpec {
            column: SortColumn::Name,
            direction: SortDirection::Descending,
            folders_first: true,
        };
        indices.sort_by(|&a, &b| compare_entries(&store, a, b, desc_folders));
        assert_eq!(indices, vec![d_zeta, d_beta, f_omega, f_alpha]);

        let asc_mixed = SortSpec {
            column: SortColumn::Name,
            direction: SortDirection::Ascending,
            folders_first: false,
        };
        indices.sort_by(|&a, &b| compare_entries(&store, a, b, asc_mixed));
        assert_eq!(indices, vec![f_alpha, d_beta, f_omega, d_zeta]);
    }

    #[test]
    fn test_natural_cmp_huge_numbers_unicode_and_order_axioms() {
        // Arbitrary-length numbers must never overflow u64/u128.
        assert_eq!(
            natural_cmp(
                "item999999999999999999999999999999999999999",
                "item1000000000000000000000000000000000000000"
            ),
            Ordering::Less
        );

        // Unicode case folding and numeric runs.
        assert_eq!(natural_cmp("Äpfel2", "äpfel10"), Ordering::Less);
        assert_eq!(natural_cmp("दस्तावेज़2.txt", "दस्तावेज़10.txt"), Ordering::Less);
        assert_eq!(natural_cmp("🚀2", "🚀10"), Ordering::Less);
        assert_eq!(natural_cmp("İ2", "i\u{307}10"), Ordering::Less);

        // Verify strict weak ordering axioms (reflexive, antisymmetric, transitive) and exact
        // parity between the ASCII fast path and Unicode fallback on a tricky set.
        let samples = [
            "",
            "-1",
            "0",
            "00",
            "000",
            "001",
            "01",
            "1",
            "001a",
            "1a",
            "1b",
            "2",
            "10",
            "a",
            "A",
            "file1.txt",
            "file01.txt",
            "File2.txt",
            "file10.txt",
            "İa",
            "i\u{307}a",
            "i\u{307}b",
            "Ä2",
            "ä10",
            "🚀1",
            "🚀2",
        ];

        for &x in &samples {
            assert_eq!(
                natural_cmp(x, x),
                Ordering::Equal,
                "reflexivity failed for {x:?}"
            );
            for &y in &samples {
                let xy = natural_cmp(x, y);
                let xy_uni = natural_cmp_unicode(x, y);
                assert_eq!(
                    xy, xy_uni,
                    "fast path diverged from Unicode fallback for {x:?} vs {y:?}"
                );

                let yx = natural_cmp(y, x);
                assert_eq!(xy, yx.reverse(), "antisymmetry failed for {x:?} vs {y:?}");
                for &z in &samples {
                    let yz = natural_cmp(y, z);
                    let xz = natural_cmp(x, z);
                    if xy == Ordering::Less && yz == Ordering::Less {
                        assert_eq!(
                            xz,
                            Ordering::Less,
                            "transitivity (<) failed: {x:?} < {y:?} < {z:?}"
                        );
                    }
                    if xy == Ordering::Equal && yz == Ordering::Equal {
                        assert_eq!(
                            xz,
                            Ordering::Equal,
                            "transitivity (==) failed: {x:?} == {y:?} == {z:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_compare_entries_columns_and_serde() {
        fn assert_serde<T: serde::Serialize + for<'de> serde::Deserialize<'de>>() {}
        assert_serde::<SortColumn>();
        assert_serde::<SortDirection>();
        assert_serde::<SortSpec>();

        let mut store = EntryStore::new();
        let a = store.push("b.txt", 200, 3000, 1000, FILE_ATTRIBUTE_ARCHIVE);
        let b = store.push("a.rs", 100, 1000, 1000, FILE_ATTRIBUTE_HIDDEN);
        let c = store.push("c.bin", 300, 2000, 1000, 0);

        let mut idx = vec![a, b, c];

        idx.sort_by(|&x, &y| {
            compare_entries(
                &store,
                x,
                y,
                SortSpec {
                    column: SortColumn::Size,
                    direction: SortDirection::Ascending,
                    folders_first: true,
                },
            )
        });
        assert_eq!(idx, vec![b, a, c]);

        idx.sort_by(|&x, &y| {
            compare_entries(
                &store,
                x,
                y,
                SortSpec {
                    column: SortColumn::Modified,
                    direction: SortDirection::Descending,
                    folders_first: true,
                },
            )
        });
        assert_eq!(idx, vec![a, c, b]);

        idx.sort_by(|&x, &y| {
            compare_entries(
                &store,
                x,
                y,
                SortSpec {
                    column: SortColumn::Type,
                    direction: SortDirection::Ascending,
                    folders_first: true,
                },
            )
        });
        assert_eq!(idx, vec![c, b, a]);

        idx.sort_by(|&x, &y| {
            compare_entries(
                &store,
                x,
                y,
                SortSpec {
                    column: SortColumn::Attributes,
                    direction: SortDirection::Ascending,
                    folders_first: true,
                },
            )
        });
        assert_eq!(idx, vec![c, b, a]);
    }

    #[test]
    fn test_natural_cmp_long_paths_unicode_and_dots() {
        // Long paths > 260 chars (MAX_PATH) with Unicode, dots, and numeric runs.
        let deep_prefix = format!("{}दस्तावेज़\\", "dir_segment_12345\\".repeat(16));
        let p2 = format!("{deep_prefix}🚀report.v2.tar.gz");
        let p10 = format!("{deep_prefix}🚀report.v10.tar.gz");
        let p100 = format!("{deep_prefix}🚀Report.v100.tar.gz");
        assert!(p2.chars().count() > 260);

        assert_eq!(natural_cmp(&p2, &p10), Ordering::Less);
        assert_eq!(natural_cmp(&p10, &p100), Ordering::Less);
        assert_eq!(natural_cmp(&p2, &p100), Ordering::Less);

        // 32,767-char extended-length paths with Unicode + dots + trailing natural numbers.
        let ext_prefix = "दस्तावेज़\\";
        let tail_2 = "\\🚀file.2.txt";
        let tail_02 = "\\🚀file.02.txt";
        let tail_10 = "\\🚀file.10.txt";
        let pad_len = 32_767 - ext_prefix.chars().count() - tail_10.chars().count();
        let long_prefix = format!("{ext_prefix}{}", "a".repeat(pad_len));
        let long_2 = format!("{long_prefix}{tail_2}");
        let long_02 = format!("{long_prefix}{tail_02}");
        let long_10 = format!("{long_prefix}{tail_10}");
        assert_eq!(long_02.chars().count(), 32_767);
        assert_eq!(long_10.chars().count(), 32_767);
        assert_eq!(natural_cmp(&long_02, &long_2), Ordering::Less);
        assert_eq!(natural_cmp(&long_2, &long_10), Ordering::Less);
        assert_eq!(natural_cmp(&long_02, &long_10), Ordering::Less);

        // Sort long-path entries via EntryStore + compare_entries.
        let mut store = EntryStore::new();
        let i100 = store.push(&p100, 100, 1, 1, FILE_ATTRIBUTE_ARCHIVE);
        let i2 = store.push(&p2, 2, 1, 1, FILE_ATTRIBUTE_ARCHIVE);
        let i10 = store.push(&p10, 10, 1, 1, FILE_ATTRIBUTE_ARCHIVE);
        let i_ext10 = store.push(&long_10, 10, 1, 1, FILE_ATTRIBUTE_ARCHIVE);
        let i_ext2 = store.push(&long_2, 2, 1, 1, FILE_ATTRIBUTE_ARCHIVE);
        let i_ext02 = store.push(&long_02, 2, 1, 1, FILE_ATTRIBUTE_ARCHIVE);

        let mut order = vec![i100, i2, i10];
        order.sort_by(|&a, &b| compare_entries(&store, a, b, SortSpec::default()));
        assert_eq!(order, vec![i2, i10, i100]);

        let mut ext_order = vec![i_ext10, i_ext2, i_ext02];
        ext_order.sort_by(|&a, &b| compare_entries(&store, a, b, SortSpec::default()));
        assert_eq!(ext_order, vec![i_ext02, i_ext2, i_ext10]);
    }
}
