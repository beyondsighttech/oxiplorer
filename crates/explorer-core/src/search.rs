//! Parallel recursive directory search with cycle protection and generation cancellation.
//!
//! Traverses subdirectories using `rayon`'s work-stealing pool and the shared
//! `FindFirstFileExW` enumerator from [`crate::fs_enum`], evaluating each entry with
//! [`FilterQuery::matches`] while never recursing into directory reparse points
//! (junctions, symlinks, or volume mount points).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use crossbeam_channel::Sender;

use crate::filter::FilterQuery;
use crate::fs_enum::{scan_directory_entries, EnumEntry, GenerationCounter, ScanControl};
use crate::model::{
    compute_ext_offset, EntryRef, FileFlags, FileMeta, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, NO_EXT_OFFSET,
};

/// Number of matching hits buffered per worker before streaming a [`SearchEvent::Hits`] batch.
const SEARCH_BATCH_SIZE: usize = 256;
/// Entry cadence for cooperative cancellation checks inside each directory scan.
const CANCEL_CHECK_INTERVAL: usize = 256;

/// Single matching entry yielded by [`spawn_recursive_search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// Path relative to the search root (Windows `\` separators, no leading `\`).
    pub rel_path: String,
    /// Full filesystem path to the matching entry.
    pub full_path: PathBuf,
    /// Logical file size in bytes (`0` for directories).
    pub size: u64,
    /// Last-write timestamp in raw Windows `FILETIME`.
    pub modified_ft: u64,
    /// Raw Win32 `FILE_ATTRIBUTE_*` bitmask.
    pub attributes: u32,
}

/// Streaming event emitted by [`spawn_recursive_search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchEvent {
    /// A batch of matching search hits for search generation `gen`.
    Hits { gen: u64, hits: Vec<SearchHit> },
    /// Recursive search completed for generation `gen` with `total` matching hits.
    Finished { gen: u64, total: usize },
}

struct SearchContext {
    query: FilterQuery,
    show_hidden: bool,
    gen: u64,
    counter: GenerationCounter,
    tx: Sender<SearchEvent>,
    on_notify: Option<Arc<dyn Fn() + Send + Sync>>,
    total: AtomicUsize,
    disconnected: AtomicBool,
}

impl SearchContext {
    #[inline]
    fn is_cancelled(&self) -> bool {
        self.disconnected.load(Ordering::Acquire) || self.counter.current() != self.gen
    }

    #[inline]
    fn notify(&self) {
        if let Some(cb) = &self.on_notify {
            cb();
        }
    }

    fn flush_hits(&self, local_hits: &mut Vec<SearchHit>, reserve_next: bool) {
        if local_hits.is_empty() {
            return;
        }
        if self.is_cancelled() {
            local_hits.clear();
            return;
        }
        let batch = if reserve_next {
            std::mem::replace(local_hits, Vec::with_capacity(SEARCH_BATCH_SIZE))
        } else {
            std::mem::take(local_hits)
        };
        let count = batch.len();
        if self
            .tx
            .send(SearchEvent::Hits {
                gen: self.gen,
                hits: batch,
            })
            .is_err()
        {
            self.disconnected.store(true, Ordering::Release);
            return;
        }
        self.total.fetch_add(count, Ordering::AcqRel);
        self.notify();
    }
}

#[inline]
fn entry_matches_query(query: &FilterQuery, entry: &EnumEntry) -> bool {
    if query.is_empty() {
        return true;
    }

    let flags = FileFlags::from_attributes(entry.attributes);
    let ext_offset = compute_ext_offset(&entry.name, flags.is_dir());
    let ext = if ext_offset == NO_EXT_OFFSET {
        ""
    } else {
        &entry.name[usize::from(ext_offset)..]
    };

    let meta = FileMeta {
        size: entry.size,
        modified_ft: entry.modified_ft,
        created_ft: entry.created_ft,
        name_offset: 0,
        attributes: entry.attributes,
        name_len: entry.name.len().min(usize::from(u16::MAX)) as u16,
        ext_offset,
        flags,
    };

    let entry_ref = EntryRef {
        index: 0,
        name: &entry.name,
        ext,
        meta: &meta,
    };

    query.matches(entry_ref)
}

#[inline]
fn join_rel_path(parent_rel: &str, name: &str) -> String {
    if parent_rel.is_empty() {
        name.to_string()
    } else {
        let mut s = String::with_capacity(parent_rel.len() + 1 + name.len());
        s.push_str(parent_rel);
        s.push('\\');
        s.push_str(name);
        s
    }
}

fn walk_subtree<'scope>(
    scope: &rayon::Scope<'scope>,
    initial_dir: PathBuf,
    initial_rel: String,
    ctx: &'scope SearchContext,
) {
    let mut cur_dir = initial_dir;
    let mut cur_rel = initial_rel;
    let mut local_hits = Vec::with_capacity(SEARCH_BATCH_SIZE);

    loop {
        if ctx.is_cancelled() {
            return;
        }

        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        let mut since_check = 0usize;

        // Per-directory OS errors (e.g. ERROR_ACCESS_DENIED on protected system folders)
        // are skipped so the rest of the search tree continues normally.
        let _ = scan_directory_entries(&cur_dir, |entry| {
            since_check += 1;
            if since_check >= CANCEL_CHECK_INTERVAL {
                since_check = 0;
                if ctx.is_cancelled() {
                    return ScanControl::Stop;
                }
            }

            if !ctx.show_hidden && (entry.attributes & FILE_ATTRIBUTE_HIDDEN) != 0 {
                return ScanControl::Continue;
            }

            let is_dir = (entry.attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
            let is_reparse = (entry.attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
            let matched = entry_matches_query(&ctx.query, &entry);
            let should_recurse = is_dir && !is_reparse;

            if matched || should_recurse {
                let rel_path = join_rel_path(&cur_rel, &entry.name);
                let full_path = cur_dir.join(&entry.name);

                if matched && should_recurse {
                    local_hits.push(SearchHit {
                        rel_path: rel_path.clone(),
                        full_path: full_path.clone(),
                        size: entry.size,
                        modified_ft: entry.modified_ft,
                        attributes: entry.attributes,
                    });
                    subdirs.push((full_path, rel_path));
                } else if matched {
                    local_hits.push(SearchHit {
                        rel_path,
                        full_path,
                        size: entry.size,
                        modified_ft: entry.modified_ft,
                        attributes: entry.attributes,
                    });
                } else {
                    subdirs.push((full_path, rel_path));
                }

                if local_hits.len() >= SEARCH_BATCH_SIZE {
                    ctx.flush_hits(&mut local_hits, true);
                    if ctx.is_cancelled() {
                        return ScanControl::Stop;
                    }
                }
            }

            ScanControl::Continue
        });

        if ctx.is_cancelled() {
            return;
        }

        // Iteratively descend into the first subdirectory (O(1) stack depth even on deeply
        // nested trees) while spawning sibling subdirectories onto rayon's work-stealing pool.
        let mut iter = subdirs.into_iter();
        if let Some((next_dir, next_rel)) = iter.next() {
            for (sib_dir, sib_rel) in iter {
                scope.spawn(move |s| walk_subtree(s, sib_dir, sib_rel, ctx));
            }
            cur_dir = next_dir;
            cur_rel = next_rel;
        } else {
            break;
        }
    }

    if !local_hits.is_empty() && !ctx.is_cancelled() {
        ctx.flush_hits(&mut local_hits, false);
    }
}

/// Spawns a parallel recursive search rooted at `root`, matching entries against `query`.
///
/// Streams matching [`SearchEvent::Hits`] batches as they are discovered across `rayon`
/// workers, skipping hidden entries when `show_hidden` is `false` and never descending into
/// directory reparse points (`FILE_ATTRIBUTE_REPARSE_POINT`) to avoid junction/symlink loops.
/// Terminates promptly when `counter.current() != gen` or when the receiver disconnects.
pub fn spawn_recursive_search(
    root: PathBuf,
    query: FilterQuery,
    show_hidden: bool,
    gen: u64,
    counter: GenerationCounter,
    tx: Sender<SearchEvent>,
    on_notify: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let _ = thread::Builder::new()
        .name("rexplorer-search".to_string())
        .spawn(move || {
            let ctx = SearchContext {
                query,
                show_hidden,
                gen,
                counter,
                tx,
                on_notify,
                total: AtomicUsize::new(0),
                disconnected: AtomicBool::new(false),
            };

            if ctx.is_cancelled() {
                return;
            }

            rayon::scope(|s| {
                walk_subtree(s, root, String::new(), &ctx);
            });

            if !ctx.is_cancelled() {
                let total = ctx.total.load(Ordering::Acquire);
                if ctx.tx.send(SearchEvent::Finished { gen, total }).is_ok() {
                    ctx.notify();
                }
            }
        });
}
