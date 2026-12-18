//! Compact Structure-of-Arrays (SoA) directory entry storage.

use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

/// Win32 `FILE_ATTRIBUTE_READONLY`.
pub const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
/// Win32 `FILE_ATTRIBUTE_HIDDEN`.
pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
/// Win32 `FILE_ATTRIBUTE_SYSTEM`.
pub const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
/// Win32 `FILE_ATTRIBUTE_DIRECTORY`.
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
/// Win32 `FILE_ATTRIBUTE_ARCHIVE`.
pub const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x0000_0020;
/// Win32 `FILE_ATTRIBUTE_REPARSE_POINT`.
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
/// Win32 `FILE_ATTRIBUTE_OFFLINE`.
pub const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
/// Win32 `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` (OneDrive / cloud placeholder).
pub const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Sentinel stored in [`FileMeta::ext_offset`] when an entry has no extension.
pub const NO_EXT_OFFSET: u16 = u16::MAX;

/// Compact bitmask for fast entry classification without inspecting raw Win32 attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FileFlags(u16);

impl FileFlags {
    /// Empty flag set.
    pub const NONE: Self = Self(0);
    /// Entry is a directory.
    pub const DIR: Self = Self(1 << 0);
    /// Entry has the hidden attribute.
    pub const HIDDEN: Self = Self(1 << 1);
    /// Entry has the system attribute.
    pub const SYSTEM: Self = Self(1 << 2);
    /// Entry is read-only.
    pub const READONLY: Self = Self(1 << 3);
    /// Entry is a reparse point (symlink, junction, mount point, etc.).
    pub const REPARSE: Self = Self(1 << 4);
    /// Entry data is offline or a cloud placeholder (`OFFLINE` or `RECALL_ON_DATA_ACCESS`).
    pub const OFFLINE: Self = Self(1 << 5);

    const ALL_MASK: u16 = Self::DIR.0
        | Self::HIDDEN.0
        | Self::SYSTEM.0
        | Self::READONLY.0
        | Self::REPARSE.0
        | Self::OFFLINE.0;

    /// Returns an empty flag set.
    #[must_use]
    pub const fn empty() -> Self {
        Self::NONE
    }

    /// Returns the raw underlying bitmask.
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Constructs flags from raw bits, discarding unknown bits.
    #[must_use]
    pub const fn from_bits_truncate(bits: u16) -> Self {
        Self(bits & Self::ALL_MASK)
    }

    /// Derives quick [`FileFlags`] from a raw Win32 `FILE_ATTRIBUTE_*` bitmask.
    #[must_use]
    pub const fn from_attributes(attributes: u32) -> Self {
        let mut bits = 0u16;
        if (attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            bits |= Self::DIR.0;
        }
        if (attributes & FILE_ATTRIBUTE_HIDDEN) != 0 {
            bits |= Self::HIDDEN.0;
        }
        if (attributes & FILE_ATTRIBUTE_SYSTEM) != 0 {
            bits |= Self::SYSTEM.0;
        }
        if (attributes & FILE_ATTRIBUTE_READONLY) != 0 {
            bits |= Self::READONLY.0;
        }
        if (attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            bits |= Self::REPARSE.0;
        }
        if (attributes & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)) != 0 {
            bits |= Self::OFFLINE.0;
        }
        Self(bits)
    }

    /// Returns `true` if all flags in `other` are set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if no flags are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if [`FileFlags::DIR`] is set.
    #[must_use]
    pub const fn is_dir(self) -> bool {
        self.contains(Self::DIR)
    }

    /// Returns `true` if [`FileFlags::HIDDEN`] is set.
    #[must_use]
    pub const fn is_hidden(self) -> bool {
        self.contains(Self::HIDDEN)
    }

    /// Returns `true` if [`FileFlags::SYSTEM`] is set.
    #[must_use]
    pub const fn is_system(self) -> bool {
        self.contains(Self::SYSTEM)
    }

    /// Returns `true` if [`FileFlags::READONLY`] is set.
    #[must_use]
    pub const fn is_readonly(self) -> bool {
        self.contains(Self::READONLY)
    }

    /// Returns `true` if [`FileFlags::REPARSE`] is set.
    #[must_use]
    pub const fn is_reparse(self) -> bool {
        self.contains(Self::REPARSE)
    }

    /// Returns `true` if [`FileFlags::OFFLINE`] is set.
    #[must_use]
    pub const fn is_offline(self) -> bool {
        self.contains(Self::OFFLINE)
    }
}

impl BitOr for FileFlags {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for FileFlags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for FileFlags {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for FileFlags {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Compact per-entry metadata record (40 bytes, `Copy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileMeta {
    /// Logical file size in bytes (typically `0` for directories).
    pub size: u64,
    /// Last-write timestamp in raw Windows `FILETIME` (100-ns ticks since 1601-01-01 UTC).
    pub modified_ft: u64,
    /// Creation timestamp in raw Windows `FILETIME`.
    pub created_ft: u64,
    /// Byte offset of this entry's UTF-8 name inside [`EntryStore`]'s contiguous arena.
    pub name_offset: u32,
    /// Raw Win32 `FILE_ATTRIBUTE_*` flags.
    pub attributes: u32,
    /// Byte length of this entry's UTF-8 name.
    pub name_len: u16,
    /// Byte offset relative to `name_offset` past the final `.` in the basename, or
    /// [`NO_EXT_OFFSET`] (`u16::MAX`) when the entry has no extension.
    pub ext_offset: u16,
    /// Derived quick bitmask flags.
    pub flags: FileFlags,
}

impl FileMeta {
    /// Returns `true` if this entry is a directory.
    #[must_use]
    #[inline]
    pub const fn is_dir(&self) -> bool {
        self.flags.is_dir()
    }

    /// Returns `true` if this entry is hidden.
    #[must_use]
    #[inline]
    pub const fn is_hidden(&self) -> bool {
        self.flags.is_hidden()
    }

    /// Returns `true` if this entry is a system file or directory.
    #[must_use]
    #[inline]
    pub const fn is_system(&self) -> bool {
        self.flags.is_system()
    }

    /// Returns `true` if this entry is read-only.
    #[must_use]
    #[inline]
    pub const fn is_readonly(&self) -> bool {
        self.flags.is_readonly()
    }

    /// Returns `true` if this entry is a reparse point.
    #[must_use]
    #[inline]
    pub const fn is_reparse(&self) -> bool {
        self.flags.is_reparse()
    }

    /// Returns `true` if this entry is offline / cloud-only.
    #[must_use]
    #[inline]
    pub const fn is_offline(&self) -> bool {
        self.flags.is_offline()
    }

    /// Returns `true` if this entry has a non-empty file extension.
    #[must_use]
    #[inline]
    pub const fn has_ext(&self) -> bool {
        self.ext_offset != NO_EXT_OFFSET
    }
}

/// Borrowed view of a single entry stored in an [`EntryStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryRef<'a> {
    /// Zero-based index inside the owning [`EntryStore`].
    pub index: u32,
    /// Entry UTF-8 name (or relative path for recursive search results).
    pub name: &'a str,
    /// File extension without the leading `.`, or `""` when none / for directories.
    pub ext: &'a str,
    /// Compact entry metadata.
    pub meta: &'a FileMeta,
}

impl EntryRef<'_> {
    /// Returns `true` if this entry is a directory.
    #[must_use]
    #[inline]
    pub const fn is_dir(&self) -> bool {
        self.meta.is_dir()
    }

    /// Returns `true` if this entry is hidden.
    #[must_use]
    #[inline]
    pub const fn is_hidden(&self) -> bool {
        self.meta.is_hidden()
    }

    /// Returns the entry's byte size.
    #[must_use]
    #[inline]
    pub const fn size(&self) -> u64 {
        self.meta.size
    }

    /// Returns the entry's last-modified `FILETIME`.
    #[must_use]
    #[inline]
    pub const fn modified_ft(&self) -> u64 {
        self.meta.modified_ft
    }

    /// Returns the entry's creation `FILETIME`.
    #[must_use]
    #[inline]
    pub const fn created_ft(&self) -> u64 {
        self.meta.created_ft
    }

    /// Returns the entry's raw Win32 attribute bitmask.
    #[must_use]
    #[inline]
    pub const fn attributes(&self) -> u32 {
        self.meta.attributes
    }

    /// Returns the entry's quick [`FileFlags`].
    #[must_use]
    #[inline]
    pub const fn flags(&self) -> FileFlags {
        self.meta.flags
    }
}

/// Compact Structure-of-Arrays store holding up to millions of directory entries in two
/// contiguous heap buffers (a UTF-8 string arena and a `Vec<FileMeta>`).
#[derive(Debug, Clone, Default)]
pub struct EntryStore {
    name_utf8: String,
    entries: Vec<FileMeta>,
}

impl EntryStore {
    /// Average estimated filename length used by [`EntryStore::with_capacity`].
    const AVG_NAME_BYTES: usize = 32;

    /// Creates an empty [`EntryStore`] with zero heap allocations.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            name_utf8: String::new(),
            entries: Vec::new(),
        }
    }

    /// Creates an empty [`EntryStore`] with preallocated capacity for `capacity` entries.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_and_name_bytes(capacity, capacity.saturating_mul(Self::AVG_NAME_BYTES))
    }

    /// Creates an empty [`EntryStore`] with explicit entry count and name arena capacities.
    #[must_use]
    pub fn with_capacity_and_name_bytes(entry_capacity: usize, name_bytes_capacity: usize) -> Self {
        Self {
            name_utf8: String::with_capacity(name_bytes_capacity),
            entries: Vec::with_capacity(entry_capacity),
        }
    }

    /// Attempts to append a directory entry and return its zero-based `u32` index.
    ///
    /// Returns `None` without mutating store state if the store would exceed `u32::MAX`
    /// entries, if `name.len() > u16::MAX` UTF-8 bytes, or if the contiguous name arena
    /// would exceed `u32::MAX` bytes.
    pub fn try_push(
        &mut self,
        name: &str,
        size: u64,
        modified_ft: u64,
        created_ft: u64,
        attributes: u32,
    ) -> Option<u32> {
        let idx = u32::try_from(self.entries.len()).ok()?;
        let name_offset = u32::try_from(self.name_utf8.len()).ok()?;
        let name_len = u16::try_from(name.len()).ok()?;
        let new_arena_len = self.name_utf8.len().checked_add(name.len())?;
        u32::try_from(new_arena_len).ok()?;

        let flags = FileFlags::from_attributes(attributes);
        let ext_offset = compute_ext_offset(name, flags.is_dir());

        self.name_utf8.push_str(name);
        self.entries.push(FileMeta {
            size,
            modified_ft,
            created_ft,
            name_offset,
            attributes,
            name_len,
            ext_offset,
            flags,
        });
        Some(idx)
    }

    /// Appends a directory entry and returns its zero-based `u32` index.
    ///
    /// # Panics
    ///
    /// Panics if the store exceeds `u32::MAX` entries, if `name.len() > u16::MAX`, or if
    /// the contiguous name arena exceeds `u32::MAX` bytes. For fallible insertion of
    /// potentially oversized paths, use [`EntryStore::try_push`].
    pub fn push(
        &mut self,
        name: &str,
        size: u64,
        modified_ft: u64,
        created_ft: u64,
        attributes: u32,
    ) -> u32 {
        self.try_push(name, size, modified_ft, created_ft, attributes)
            .expect("EntryStore capacity exceeded (u32 entry count/arena or u16 name length)")
    }

    /// Returns the number of entries stored.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the store contains no entries.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns a borrowed [`EntryRef`] for `idx`, or `None` if out of bounds.
    #[must_use]
    #[inline]
    pub fn get(&self, idx: u32) -> Option<EntryRef<'_>> {
        let meta = self.entries.get(idx as usize)?;
        let name = self.slice_name(meta);
        let ext = self.slice_ext(meta);
        Some(EntryRef {
            index: idx,
            name,
            ext,
            meta,
        })
    }

    /// Returns the UTF-8 name slice for entry `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx as usize >= self.len()`.
    #[must_use]
    #[inline]
    pub fn name(&self, idx: u32) -> &str {
        self.slice_name(&self.entries[idx as usize])
    }

    /// Returns the UTF-8 extension slice (without leading `.`) for entry `idx`, or `""`
    /// if the entry has no extension or is a directory.
    ///
    /// # Panics
    ///
    /// Panics if `idx as usize >= self.len()`.
    #[must_use]
    #[inline]
    pub fn ext(&self, idx: u32) -> &str {
        self.slice_ext(&self.entries[idx as usize])
    }

    /// Returns a reference to the compact [`FileMeta`] for entry `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx as usize >= self.len()`.
    #[must_use]
    #[inline]
    pub fn meta(&self, idx: u32) -> &FileMeta {
        &self.entries[idx as usize]
    }

    /// Iterates over all entries in insertion order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = EntryRef<'_>> + '_ {
        self.entries.iter().enumerate().map(|(i, meta)| EntryRef {
            index: i as u32,
            name: self.slice_name(meta),
            ext: self.slice_ext(meta),
            meta,
        })
    }

    /// Returns total resident memory footprint in bytes (struct + allocated backing buffers).
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.entries.capacity() * std::mem::size_of::<FileMeta>()
            + self.name_utf8.capacity()
    }

    /// Clears all stored entries while retaining allocated backing capacity.
    pub fn clear(&mut self) {
        self.name_utf8.clear();
        self.entries.clear();
    }

    #[inline]
    fn slice_name(&self, meta: &FileMeta) -> &str {
        let start = meta.name_offset as usize;
        let end = start + usize::from(meta.name_len);
        &self.name_utf8[start..end]
    }

    #[inline]
    fn slice_ext(&self, meta: &FileMeta) -> &str {
        if meta.ext_offset == NO_EXT_OFFSET {
            return "";
        }
        let start = meta.name_offset as usize + usize::from(meta.ext_offset);
        let end = meta.name_offset as usize + usize::from(meta.name_len);
        &self.name_utf8[start..end]
    }
}

/// Computes relative byte offset past the last `.` in the basename of `name`.
///
/// Directories, names without a dot, leading-dot names (`.gitignore`), and trailing-dot
/// names (`foo.`) return [`NO_EXT_OFFSET`]. Because `.` (`0x2E`), `/` (`0x2F`), and `\`
/// (`0x5C`) are ASCII bytes, they never appear as UTF-8 continuation bytes, so the returned
/// offset is always a valid UTF-8 char boundary.
pub(crate) fn compute_ext_offset(name: &str, is_dir: bool) -> u16 {
    if is_dir {
        return NO_EXT_OFFSET;
    }
    let bytes = name.as_bytes();
    let base_start = bytes
        .iter()
        .rposition(|&b| b == b'\\' || b == b'/')
        .map_or(0, |pos| pos + 1);
    let base = &bytes[base_start..];
    match base.iter().rposition(|&b| b == b'.') {
        Some(dot) if dot > 0 && dot + 1 < base.len() => (base_start + dot + 1) as u16,
        _ => NO_EXT_OFFSET,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_meta_size_budget() {
        assert!(
            std::mem::size_of::<FileMeta>() <= 48,
            "FileMeta exceeded 48-byte budget: {} bytes",
            std::mem::size_of::<FileMeta>()
        );
        fn assert_copy<T: Copy>() {}
        assert_copy::<FileMeta>();
        assert_copy::<FileFlags>();
    }

    #[test]
    fn test_entry_store_unicode_dot_edge_cases() {
        let cases = [
            (".gitignore", ""),
            ("foo.", ""),
            ("README", ""),
            ("दस्तावेज़.txt", "txt"),
            ("🚀report.tar.gz", "gz"),
            ("a.b.c", "c"),
        ];

        let mut store = EntryStore::new();
        assert!(store.is_empty());
        assert_eq!(store.len(), 0);
        assert_eq!(store.memory_bytes(), std::mem::size_of::<EntryStore>());

        let mut total_name_bytes = 0usize;
        for (i, &(name, expected_ext)) in cases.iter().enumerate() {
            let idx = store.push(name, (i as u64 + 1) * 100, 1000 + i as u64, 500, 0);
            assert_eq!(idx, i as u32);
            assert_eq!(store.name(idx), name);
            assert_eq!(store.ext(idx), expected_ext);

            let entry = store.get(idx).expect("entry must exist");
            assert_eq!(entry.index, idx);
            assert_eq!(entry.name, name);
            assert_eq!(entry.ext, expected_ext);
            assert_eq!(entry.meta.size, (i as u64 + 1) * 100);
            assert_eq!(entry.meta.modified_ft, 1000 + i as u64);
            assert_eq!(entry.meta.created_ft, 500);
            total_name_bytes += name.len();
        }

        assert!(!store.is_empty());
        assert_eq!(store.len(), cases.len());
        assert!(store.get(cases.len() as u32).is_none());

        let min_expected_bytes = std::mem::size_of::<EntryStore>()
            + cases.len() * std::mem::size_of::<FileMeta>()
            + total_name_bytes;
        assert!(
            store.memory_bytes() >= min_expected_bytes,
            "memory_bytes()={} should be >= {}",
            store.memory_bytes(),
            min_expected_bytes
        );
    }

    #[test]
    fn test_entry_store_flags_dirs_and_clear() {
        let mut store = EntryStore::with_capacity(8);
        let dir_idx = store.push(
            "release.v2",
            0,
            10,
            5,
            FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_HIDDEN,
        );
        let cloud_idx = store.push(
            "cloud.bin",
            42,
            20,
            15,
            FILE_ATTRIBUTE_READONLY
                | FILE_ATTRIBUTE_SYSTEM
                | FILE_ATTRIBUTE_REPARSE_POINT
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        );
        let offline_idx = store.push("archive.zip", 99, 30, 25, FILE_ATTRIBUTE_OFFLINE);

        assert_eq!(store.ext(dir_idx), "");
        let dir_meta = store.meta(dir_idx);
        assert!(dir_meta.flags.contains(FileFlags::DIR));
        assert!(dir_meta.flags.contains(FileFlags::HIDDEN));
        assert!(!dir_meta.flags.contains(FileFlags::SYSTEM));

        let cloud_meta = store.meta(cloud_idx);
        assert!(!cloud_meta.flags.contains(FileFlags::DIR));
        assert!(cloud_meta.flags.contains(FileFlags::READONLY));
        assert!(cloud_meta.flags.contains(FileFlags::SYSTEM));
        assert!(cloud_meta.flags.contains(FileFlags::REPARSE));
        assert!(cloud_meta.flags.contains(FileFlags::OFFLINE));

        assert!(store.meta(offline_idx).flags.contains(FileFlags::OFFLINE));

        store.clear();
        assert!(store.is_empty());
        assert_eq!(store.len(), 0);
        assert!(store.get(0).is_none());

        let reused = store.push("fresh.rs", 1, 2, 3, FILE_ATTRIBUTE_ARCHIVE);
        assert_eq!(reused, 0);
        assert_eq!(store.name(0), "fresh.rs");
        assert_eq!(store.ext(0), "rs");
    }

    #[test]
    fn test_entry_store_relative_paths_and_special_dots() {
        let cases = [
            ("", ""),
            (".", ""),
            ("..", ""),
            ("...", ""),
            (".hidden.txt", "txt"),
            ("sub.dir\\README", ""),
            ("sub\\.gitignore", ""),
            ("sub\\file.rs", "rs"),
            ("nested.dir/doc.pdf", "pdf"),
        ];

        let mut store = EntryStore::new();
        for &(name, expected_ext) in &cases {
            let idx = store.push(name, 0, 0, 0, 0);
            assert_eq!(store.name(idx), name);
            assert_eq!(store.ext(idx), expected_ext, "wrong ext for {name:?}");
        }
    }

    #[test]
    fn test_entry_store_long_paths_and_try_push_overflow() {
        let mut store = EntryStore::new();

        // 1. Long path > 260 chars (Windows MAX_PATH) with Unicode and multiple dots.
        let over_max_path = format!(
            "{}दस्तावेज़\\🚀report.v1.tar.gz",
            "nested_folder_segment\\".repeat(14)
        );
        assert!(over_max_path.chars().count() > 260);
        let idx_260 = store
            .try_push(&over_max_path, 123, 456, 789, FILE_ATTRIBUTE_ARCHIVE)
            .expect("long path > 260 chars must fit");
        assert_eq!(idx_260, 0);
        assert_eq!(store.name(idx_260), over_max_path);
        assert_eq!(store.ext(idx_260), "gz");

        // 2. 32,767-char Windows NT extended-length path with Unicode + dots.
        let prefix = "दस्तावेज़\\";
        let suffix = "\\🚀final.v2.parquet";
        let pad_chars = 32_767 - prefix.chars().count() - suffix.chars().count();
        let extended_32k = format!("{prefix}{}{suffix}", "a".repeat(pad_chars));
        assert_eq!(extended_32k.chars().count(), 32_767);
        assert!(extended_32k.len() <= usize::from(u16::MAX));
        let idx_32k = store
            .try_push(&extended_32k, 4096, 1000, 900, FILE_ATTRIBUTE_ARCHIVE)
            .expect("32,767-char extended path within u16::MAX bytes must fit");
        assert_eq!(idx_32k, 1);
        assert_eq!(store.name(idx_32k), extended_32k);
        assert_eq!(store.ext(idx_32k), "parquet");

        // 3. Exact u16::MAX (65,535) UTF-8 byte boundary succeeds without sentinel collision.
        let exact_max_bytes = format!("{}.rs", "x".repeat(usize::from(u16::MAX) - 3));
        assert_eq!(exact_max_bytes.len(), usize::from(u16::MAX));
        let idx_exact = store
            .try_push(&exact_max_bytes, 1, 2, 3, 0)
            .expect("exact u16::MAX UTF-8 byte path must succeed");
        assert_eq!(idx_exact, 2);
        assert_eq!(store.name(idx_exact), exact_max_bytes);
        assert_eq!(store.ext(idx_exact), "rs");

        // 4. Valid NT extended-length path exceeding u16::MAX UTF-8 bytes (22,000 3-byte
        //    Devanagari chars = 66,000 UTF-8 bytes): try_push must return None cleanly
        //    without panicking or mutating store state.
        let oversized_utf8 = format!("{}.txt", "द".repeat(22_000));
        assert!(oversized_utf8.chars().count() < 32_767);
        assert!(oversized_utf8.len() > usize::from(u16::MAX));

        let len_before = store.len();
        let mem_before = store.memory_bytes();
        assert_eq!(store.try_push(&oversized_utf8, 99, 10, 20, 0), None);
        assert_eq!(store.len(), len_before);
        assert_eq!(store.memory_bytes(), mem_before);
        assert_eq!(store.name(idx_260), over_max_path);
        assert_eq!(store.ext(idx_260), "gz");
        assert_eq!(store.name(idx_32k), extended_32k);
        assert_eq!(store.ext(idx_32k), "parquet");
        assert_eq!(store.name(idx_exact), exact_max_bytes);
        assert_eq!(store.ext(idx_exact), "rs");

        // Subsequent valid insert still works cleanly at the next sequential index.
        let idx_after = store
            .try_push("still_ok.md", 5, 6, 7, 0)
            .expect("store must remain usable after failed try_push");
        assert_eq!(idx_after, 3);
        assert_eq!(store.name(idx_after), "still_ok.md");
        assert_eq!(store.ext(idx_after), "md");
    }
}
