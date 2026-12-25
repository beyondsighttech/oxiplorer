//! Pure-Rust Start Menu application index (Win32 shortcuts + UWP/MSIX apps).

use crate::config::AppTarget;

/// Indexed Start Menu application entry (Win32 shortcut/executable or UWP/MSIX package).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    /// Human-readable display name.
    pub display_name: String,
    /// Launch target (Win32 path or UWP AUMID).
    pub target: AppTarget,
    /// Additional searchable keywords (folder name, exe stem, package name).
    pub keywords: String,
    /// `true` if backed by a packaged UWP/MSIX AUMID.
    pub is_uwp: bool,
}

/// Fast Start Menu application index supporting prefix, substring, and subsequence ranking.
#[derive(Debug, Default, Clone)]
pub struct AppIndex {
    entries: Vec<AppEntry>,
    lower_names: Vec<String>,
    lower_keywords: Vec<String>,
}

impl AppIndex {
    /// Builds a searchable index from `entries`.
    #[must_use]
    pub fn new(entries: Vec<AppEntry>) -> Self {
        let lower_names = entries
            .iter()
            .map(|e| e.display_name.to_lowercase())
            .collect();
        let lower_keywords = entries.iter().map(|e| e.keywords.to_lowercase()).collect();
        Self {
            entries,
            lower_names,
            lower_keywords,
        }
    }

    /// Returns all indexed entries.
    #[must_use]
    pub fn entries(&self) -> &[AppEntry] {
        &self.entries
    }

    /// Searches indexed apps, ranking exact/prefix matches above word/substring/subsequence hits.
    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> Vec<&AppEntry> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return self.entries.iter().take(limit).collect();
        }

        let mut scored: Vec<(u32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, _)| {
                let name = &self.lower_names[idx];
                let kw = &self.lower_keywords[idx];
                let score = if name == &q {
                    0
                } else if name.starts_with(&q) {
                    100 + (name.len() as u32).min(900)
                } else if name
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word.starts_with(&q))
                {
                    1_000 + (name.len() as u32).min(900)
                } else if name.contains(&q) {
                    2_000 + (name.len() as u32).min(900)
                } else if kw.contains(&q) {
                    3_000 + (name.len() as u32).min(900)
                } else if is_subsequence(&q, name) {
                    4_000 + (name.len() as u32).min(900)
                } else {
                    return None;
                };
                Some((score, idx))
            })
            .collect();

        scored.sort_by(|&(sa, ia), &(sb, ib)| {
            sa.cmp(&sb)
                .then_with(|| self.lower_names[ia].cmp(&self.lower_names[ib]))
        });

        scored
            .into_iter()
            .take(limit)
            .map(|(_, idx)| &self.entries[idx])
            .collect()
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut h_chars = haystack.chars();
    for nc in needle.chars() {
        if !h_chars.any(|hc| hc == nc) {
            return false;
        }
    }
    true
}
