//! Query parsing and fast entry matching for instant directory filtering (`Ctrl+F`).

use crate::model::EntryRef;

/// Size comparison predicate parsed from tokens such as `>10MB`, `<5KB`, `>=1GB`, or `<=512B`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizePredicate {
    /// Strictly greater than `n` bytes (`>`).
    Gt(u64),
    /// Strictly less than `n` bytes (`<`).
    Lt(u64),
    /// Greater than or equal to `n` bytes (`>=`).
    Ge(u64),
    /// Less than or equal to `n` bytes (`<=`).
    Le(u64),
}

impl SizePredicate {
    /// Evaluates this size predicate against a byte count.
    #[must_use]
    #[inline]
    pub const fn matches(self, size: u64) -> bool {
        match self {
            Self::Gt(n) => size > n,
            Self::Lt(n) => size < n,
            Self::Ge(n) => size >= n,
            Self::Le(n) => size <= n,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExtMatcher {
    lower: String,
    is_ascii: bool,
}

impl ExtMatcher {
    fn new(ext: &str) -> Self {
        let lower = ext.to_lowercase();
        let is_ascii = lower.is_ascii();
        Self { lower, is_ascii }
    }

    #[inline]
    fn matches(&self, entry_ext: &str) -> bool {
        if entry_ext.is_empty() {
            return false;
        }
        if self.is_ascii && entry_ext.is_ascii() {
            entry_ext.eq_ignore_ascii_case(&self.lower)
        } else {
            entry_ext.to_lowercase() == self.lower
        }
    }

    fn heap_bytes(&self) -> usize {
        self.lower.capacity()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NamePredicate {
    Substring { lower: String, is_ascii: bool },
    Glob { lower: String, is_ascii: bool },
}

impl NamePredicate {
    fn new(token: &str) -> Self {
        let lower = token.to_lowercase();
        let is_ascii = lower.is_ascii();
        if lower.contains('*') || lower.contains('?') {
            Self::Glob { lower, is_ascii }
        } else {
            Self::Substring { lower, is_ascii }
        }
    }

    #[inline]
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::Substring { lower, is_ascii } => {
                if *is_ascii && name.is_ascii() {
                    contains_ascii_ci(name.as_bytes(), lower.as_bytes())
                } else {
                    name.to_lowercase().contains(lower.as_str())
                }
            }
            Self::Glob { lower, is_ascii } => {
                if *is_ascii && name.is_ascii() {
                    glob_match_ascii_ci(name.as_bytes(), lower.as_bytes())
                } else {
                    glob_match_unicode(name, lower)
                }
            }
        }
    }

    fn heap_bytes(&self) -> usize {
        match self {
            Self::Substring { lower, .. } | Self::Glob { lower, .. } => lower.capacity(),
        }
    }
}

/// Parsed directory filter query supporting case-insensitive substrings, `*`/`?` globs,
/// `ext:<extension>`, and size comparisons (`>`, `<`, `>=`, `<=`).
///
/// Whitespace-separated tokens are combined with logical AND. Size predicates match files
/// only (directories have no logical file size and do not match size filters).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FilterQuery {
    sizes: Vec<SizePredicate>,
    exts: Vec<ExtMatcher>,
    names: Vec<NamePredicate>,
    excluded: Vec<NamePredicate>,
    files_only: bool,
    folders_only: bool,
}

impl FilterQuery {
    /// Parses a whitespace-delimited filter query string.
    ///
    /// Recognized token forms:
    /// - `ext:<e>` (case-insensitive, optional leading `.` stripped)
    /// - `>N[B|KB|MB|GB|TB]`, `<N[...]`, `>=N[...]`, `<=N[...]` (binary 1024-based units,
    ///   integer or decimal values such as `>1.5MB`)
    /// - Wildcard globs containing `*` or `?` (case-insensitive full-name match)
    /// - Quoted phrases, !excluded names or globs, kind:file and kind:folder
    /// - Plain case-insensitive substring tokens
    ///
    /// Malformed size or `ext:` tokens gracefully degrade to plain substring/glob tokens.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let mut sizes = Vec::new();
        let mut exts = Vec::new();
        let mut names = Vec::new();

        let mut excluded = Vec::new();
        let mut files_only = false;
        let mut folders_only = false;
        let mut rest = raw.trim_start();
        while !rest.is_empty() {
            let negated = rest.starts_with('!') && rest[1..].starts_with('"');
            let after_bang = if negated { &rest[1..] } else { rest };
            if let Some(quoted) = after_bang.strip_prefix('"') {
                let (phrase, tail) = quoted.split_once('"').unwrap_or((quoted, ""));
                if !phrase.is_empty() {
                    let predicates = if negated { &mut excluded } else { &mut names };
                    predicates.push(NamePredicate::new(phrase));
                }
                rest = tail.trim_start();
                continue;
            }
            let (token, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            rest = tail.trim_start();
            if token.eq_ignore_ascii_case("kind:file") {
                files_only = true;
                continue;
            }
            if token.eq_ignore_ascii_case("kind:folder") {
                folders_only = true;
                continue;
            }
            if let Some(pattern) = token.strip_prefix('!').filter(|p| !p.is_empty()) {
                excluded.push(NamePredicate::new(pattern));
                continue;
            }
            if token.len() > 4 && token.as_bytes()[..4].eq_ignore_ascii_case(b"ext:") {
                let raw_ext = token[4..].trim_start_matches('.');
                if !raw_ext.is_empty() {
                    exts.push(ExtMatcher::new(raw_ext));
                    continue;
                }
            }

            if let Some(size_pred) = parse_size_predicate(token) {
                sizes.push(size_pred);
                continue;
            }

            names.push(NamePredicate::new(token));
        }

        Self {
            sizes,
            exts,
            names,
            excluded,
            files_only,
            folders_only,
        }
    }

    /// Returns `true` if the query contains no predicates and matches every entry.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.sizes.is_empty()
            && self.exts.is_empty()
            && self.names.is_empty()
            && self.excluded.is_empty()
            && !self.files_only
            && !self.folders_only
    }

    /// Returns `true` if `entry` satisfies all predicates in this query.
    ///
    /// Evaluates cheap metadata checks (size, then extension) before scanning full filenames.
    #[must_use]
    #[inline]
    pub fn matches(&self, entry: EntryRef<'_>) -> bool {
        if (self.files_only && entry.is_dir()) || (self.folders_only && !entry.is_dir()) {
            return false;
        }
        if !self.sizes.is_empty() {
            if entry.is_dir() {
                return false;
            }
            let size = entry.size();
            for &pred in &self.sizes {
                if !pred.matches(size) {
                    return false;
                }
            }
        }

        for ext in &self.exts {
            if !ext.matches(entry.ext) {
                return false;
            }
        }

        for pred in &self.names {
            if !pred.matches(entry.name) {
                return false;
            }
        }

        !self.excluded.iter().any(|p| p.matches(entry.name))
    }

    /// Returns heap bytes owned by this parsed query (excluding `size_of::<Self>()`).
    #[must_use]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.sizes.capacity() * std::mem::size_of::<SizePredicate>()
            + self.exts.capacity() * std::mem::size_of::<ExtMatcher>()
            + self.exts.iter().map(ExtMatcher::heap_bytes).sum::<usize>()
            + (self.names.capacity() + self.excluded.capacity())
                * std::mem::size_of::<NamePredicate>()
            + self
                .names
                .iter()
                .chain(&self.excluded)
                .map(NamePredicate::heap_bytes)
                .sum::<usize>()
    }
}

fn parse_size_predicate(token: &str) -> Option<SizePredicate> {
    let (ctor, rest): (fn(u64) -> SizePredicate, &str) = if let Some(r) = token.strip_prefix(">=") {
        (SizePredicate::Ge, r)
    } else if let Some(r) = token.strip_prefix("<=") {
        (SizePredicate::Le, r)
    } else if let Some(r) = token.strip_prefix('>') {
        (SizePredicate::Gt, r)
    } else {
        (SizePredicate::Lt, token.strip_prefix('<')?)
    };

    let bytes = parse_byte_size(rest)?;
    Some(ctor(bytes))
}

fn parse_byte_size(input: &str) -> Option<u64> {
    if input.is_empty() {
        return None;
    }

    let bytes = input.as_bytes();
    let mut num_end = 0usize;
    let mut seen_dot = false;
    while num_end < bytes.len() {
        let b = bytes[num_end];
        if b.is_ascii_digit() {
            num_end += 1;
        } else if b == b'.' && !seen_dot {
            seen_dot = true;
            num_end += 1;
        } else {
            break;
        }
    }

    let num_str = &input[..num_end];
    let unit_str = &input[num_end..];

    let unit_mult: u128 = if unit_str.is_empty() || unit_str.eq_ignore_ascii_case("b") {
        1
    } else if unit_str.eq_ignore_ascii_case("k")
        || unit_str.eq_ignore_ascii_case("kb")
        || unit_str.eq_ignore_ascii_case("kib")
    {
        1024
    } else if unit_str.eq_ignore_ascii_case("m")
        || unit_str.eq_ignore_ascii_case("mb")
        || unit_str.eq_ignore_ascii_case("mib")
    {
        1024 * 1024
    } else if unit_str.eq_ignore_ascii_case("g")
        || unit_str.eq_ignore_ascii_case("gb")
        || unit_str.eq_ignore_ascii_case("gib")
    {
        1024 * 1024 * 1024
    } else if unit_str.eq_ignore_ascii_case("t")
        || unit_str.eq_ignore_ascii_case("tb")
        || unit_str.eq_ignore_ascii_case("tib")
    {
        1024 * 1024 * 1024 * 1024
    } else {
        return None;
    };

    let (whole_str, frac_str) = match num_str.split_once('.') {
        Some((w, f)) => (w, f),
        None => (num_str, ""),
    };

    if whole_str.is_empty() && frac_str.is_empty() {
        return None;
    }

    let whole: u128 = if whole_str.is_empty() {
        0
    } else {
        whole_str.parse().ok()?
    };
    let bytes_whole = whole.checked_mul(unit_mult)?;

    let bytes_frac: u128 = if frac_str.is_empty() {
        0
    } else {
        let clamped_len = frac_str.len().min(18);
        let frac_val: u128 = frac_str[..clamped_len].parse().ok()?;
        let scale = 10u128.pow(clamped_len as u32);
        frac_val.checked_mul(unit_mult)? / scale
    };

    u64::try_from(bytes_whole.checked_add(bytes_frac)?).ok()
}

/// Zero-allocation ASCII case-insensitive substring search where `needle_lower` is pre-lowercased.
#[inline]
fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if nlen > haystack.len() {
        return false;
    }
    let first = needle_lower[0];
    let tail = &needle_lower[1..];
    let limit = haystack.len() - nlen;

    for i in 0..=limit {
        if haystack[i].to_ascii_lowercase() == first {
            let mut matched = true;
            for (j, &nb) in tail.iter().enumerate() {
                if haystack[i + 1 + j].to_ascii_lowercase() != nb {
                    matched = false;
                    break;
                }
            }
            if matched {
                return true;
            }
        }
    }
    false
}

/// Iterative O(N*M) wildcard matcher (`*` and `?`) on ASCII bytes where `pat_lower` is
/// pre-lowercased. Zero allocations and immune to catastrophic backtracking.
fn glob_match_ascii_ci(text: &[u8], pat_lower: &[u8]) -> bool {
    let mut ti = 0usize;
    let mut pi = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < text.len() {
        if pi < pat_lower.len()
            && (pat_lower[pi] == b'?' || pat_lower[pi] == text[ti].to_ascii_lowercase())
        {
            ti += 1;
            pi += 1;
        } else if pi < pat_lower.len() && pat_lower[pi] == b'*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < pat_lower.len() && pat_lower[pi] == b'*' {
        pi += 1;
    }

    pi == pat_lower.len()
}

fn glob_match_unicode(text: &str, pat_lower: &str) -> bool {
    let text_chars: Vec<char> = text.to_lowercase().chars().collect();
    let pat_chars: Vec<char> = pat_lower.chars().collect();

    let mut ti = 0usize;
    let mut pi = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < text_chars.len() {
        if pi < pat_chars.len() && (pat_chars[pi] == '?' || pat_chars[pi] == text_chars[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < pat_chars.len() && pat_chars[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < pat_chars.len() && pat_chars[pi] == '*' {
        pi += 1;
    }

    pi == pat_chars.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EntryStore, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY};

    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;

    #[test]
    fn test_filter_query_predicates() {
        let mut store = EntryStore::new();
        let inv_pdf_big = store.push("Invoice_Q4.PDF", 2 * MB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let inv_pdf_small = store.push("invoice_q1.pdf", 512 * KB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let inv_txt_big = store.push("invoice_notes.txt", 2 * MB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let rep_pdf = store.push("Report_2026.pdf", 12 * MB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let rep_prefix = store.push("my_report_2026.pdf", 12 * MB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let abc_txt = store.push("AbC.TXT", 4 * KB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let ac_txt = store.push("ac.txt", 4 * KB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let abbc_txt = store.push("abbc.txt", 4 * KB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let unicode_glob = store.push("aéc.txt", 4 * KB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let main_rs = store.push("main.rs", 5 * KB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let lib_rs = store.push("LIB.RS", 10 * MB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let rs_no_ext = store.push("rs", 100, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let dir_rs = store.push("folder.rs", 0, 0, 0, FILE_ATTRIBUTE_DIRECTORY);
        let unicode_doc = store.push("दस्तावेज़_Äpfel.txt", 256, 0, 0, FILE_ATTRIBUTE_ARCHIVE);

        // Empty / whitespace query matches everything.
        let empty = FilterQuery::parse("   \t\n ");
        assert!(empty.is_empty());
        for entry in store.iter() {
            assert!(empty.matches(entry));
        }

        // Case-insensitive substring (ASCII + Unicode).
        let q_sub = FilterQuery::parse("INVOICE");
        assert!(!q_sub.is_empty());
        assert!(q_sub.matches(store.get(inv_pdf_big).unwrap()));
        assert!(q_sub.matches(store.get(inv_pdf_small).unwrap()));
        assert!(q_sub.matches(store.get(inv_txt_big).unwrap()));
        assert!(!q_sub.matches(store.get(rep_pdf).unwrap()));

        let q_uni = FilterQuery::parse("äpfel");
        assert!(q_uni.matches(store.get(unicode_doc).unwrap()));
        assert!(!q_uni.matches(store.get(main_rs).unwrap()));

        // Wildcard globs: report_*.pdf and a?c.txt.
        let q_glob_star = FilterQuery::parse("report_*.pdf");
        assert!(q_glob_star.matches(store.get(rep_pdf).unwrap()));
        assert!(!q_glob_star.matches(store.get(rep_prefix).unwrap()));
        assert!(!q_glob_star.matches(store.get(inv_pdf_big).unwrap()));

        let q_glob_q = FilterQuery::parse("a?c.txt");
        assert!(q_glob_q.matches(store.get(abc_txt).unwrap()));
        assert!(q_glob_q.matches(store.get(unicode_glob).unwrap()));
        assert!(!q_glob_q.matches(store.get(ac_txt).unwrap()));
        assert!(!q_glob_q.matches(store.get(abbc_txt).unwrap()));

        // Extension filter: ext:rs (also with leading dot / uppercase).
        let q_ext = FilterQuery::parse("ext:rs");
        assert!(q_ext.matches(store.get(main_rs).unwrap()));
        assert!(q_ext.matches(store.get(lib_rs).unwrap()));
        assert!(!q_ext.matches(store.get(rs_no_ext).unwrap()));
        assert!(!q_ext.matches(store.get(dir_rs).unwrap()));

        let q_ext_dot = FilterQuery::parse("EXT:.RS");
        assert!(q_ext_dot.matches(store.get(main_rs).unwrap()));
        assert!(!q_ext_dot.matches(store.get(rep_pdf).unwrap()));

        // Size predicates: >10MB, <5KB, >=10MB, <=5KB, decimals.
        let q_gt_10mb = FilterQuery::parse(">10MB");
        assert!(q_gt_10mb.matches(store.get(rep_pdf).unwrap())); // 12 MB
        assert!(!q_gt_10mb.matches(store.get(lib_rs).unwrap())); // exactly 10 MB
        assert!(!q_gt_10mb.matches(store.get(dir_rs).unwrap()));

        let q_ge_10mb = FilterQuery::parse(">=10MB");
        assert!(q_ge_10mb.matches(store.get(rep_pdf).unwrap()));
        assert!(q_ge_10mb.matches(store.get(lib_rs).unwrap()));
        assert!(!q_ge_10mb.matches(store.get(inv_pdf_big).unwrap()));

        let q_lt_5kb = FilterQuery::parse("<5KB");
        assert!(q_lt_5kb.matches(store.get(abc_txt).unwrap())); // 4 KB
        assert!(q_lt_5kb.matches(store.get(rs_no_ext).unwrap())); // 100 B
        assert!(!q_lt_5kb.matches(store.get(main_rs).unwrap())); // exactly 5 KB
        assert!(!q_lt_5kb.matches(store.get(dir_rs).unwrap())); // directories excluded

        let q_le_5kb = FilterQuery::parse("<=5KB");
        assert!(q_le_5kb.matches(store.get(main_rs).unwrap())); // exactly 5 KB
        assert!(q_le_5kb.matches(store.get(abc_txt).unwrap()));
        assert!(!q_le_5kb.matches(store.get(inv_pdf_small).unwrap()));
        assert!(!q_le_5kb.matches(store.get(dir_rs).unwrap()));

        let q_dec = FilterQuery::parse(">1.5MB");
        assert!(q_dec.matches(store.get(inv_pdf_big).unwrap())); // 2 MB
        assert!(!q_dec.matches(store.get(inv_pdf_small).unwrap())); // 512 KB

        // Combined tokens: `invoice ext:pdf >1MB`.
        let q_combined = FilterQuery::parse("invoice ext:pdf >1MB");
        assert!(q_combined.matches(store.get(inv_pdf_big).unwrap()));
        assert!(!q_combined.matches(store.get(inv_pdf_small).unwrap()));
        assert!(!q_combined.matches(store.get(inv_txt_big).unwrap()));
        assert!(!q_combined.matches(store.get(rep_pdf).unwrap()));
    }

    #[test]
    fn test_size_predicate_boundaries_and_glob_worst_case() {
        assert!(!SizePredicate::Gt(10).matches(10));
        assert!(SizePredicate::Gt(10).matches(11));
        assert!(SizePredicate::Ge(10).matches(10));
        assert!(!SizePredicate::Ge(10).matches(9));
        assert!(!SizePredicate::Lt(10).matches(10));
        assert!(SizePredicate::Lt(10).matches(9));
        assert!(SizePredicate::Le(10).matches(10));
        assert!(!SizePredicate::Le(10).matches(11));

        // Pathological glob must not trigger exponential recursion.
        let mut store = EntryStore::new();
        let long_a = "a".repeat(64);
        let idx = store.push(&long_a, 10, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let q = FilterQuery::parse("a*a*a*a*a*a*a*a*a*b");
        assert!(!q.matches(store.get(idx).unwrap()));

        // Malformed size / ext tokens degrade safely without panicking.
        let malformed = FilterQuery::parse("> >abc ext:");
        assert!(!malformed.is_empty());
        assert!(!malformed.matches(store.get(idx).unwrap()));
    }

    #[test]
    fn file_kind_phrases_and_exclusions_can_be_combined() {
        let mut store = EntryStore::new();
        let keep = store.push("नई report July.pdf", 3 * MB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let wrong_order = store.push("report नई July.pdf", 3 * MB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let draft = store.push("नई report draft.pdf", 3 * MB, 0, 0, FILE_ATTRIBUTE_ARCHIVE);
        let dir = store.push("नई report", 0, 0, 0, FILE_ATTRIBUTE_DIRECTORY);
        let filter = FilterQuery::parse(r#"kind:file "नई report" !draft ext:pdf >2MB"#);
        assert!(filter.matches(store.get(keep).unwrap()));
        assert!(!filter.matches(store.get(wrong_order).unwrap()));
        assert!(!filter.matches(store.get(draft).unwrap()));
        let dirs = FilterQuery::parse("KIND:Folder");
        assert!(dirs.matches(store.get(dir).unwrap()));
        assert!(!dirs.matches(store.get(keep).unwrap()));
        assert!(!FilterQuery::parse("kind:file").matches(store.get(dir).unwrap()));
        assert!(!FilterQuery::parse("!*.pdf").matches(store.get(keep).unwrap()));
        assert!(FilterQuery::parse("\"नई report").matches(store.get(keep).unwrap()));
    }
}
