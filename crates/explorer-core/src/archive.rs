//! Multi-format archive compression and extraction (`.zip`, `.7z`, `.rar`, `.iso`,
//! `.tar.gz`, `.tar.zst`, `.tar.xz`, `.tar.bz2`, `.tar`, `.cab`) with Zip-Slip protection
//! and cooperative cancellation.
//!
//! `.zip` uses the pure-Rust `zip` crate; `.7z`, `.rar` (extract), `.iso`, `.tar.*`, and `.cab`
//! use the `libarchive` library that Windows ships as `System32\archiveint.dll`.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use tempfile::{NamedTempFile, TempPath};
use windows::core::s;
use windows::Win32::Foundation::SYSTEMTIME;
use zip::read::ZipFile;
use zip::write::SimpleFileOptions;
use zip::{AesMode, CompressionMethod, ExtraField, ZipArchive, ZipWriter};

use crate::libarchive::{ArchiveReader, ArchiveWriter, EntryKind, WriterFormat};
use crate::local_time::{local_calendar, system_time_from_filetime, utc_from_local_calendar};
use crate::{CoreError, CoreResult};

/// Supported archive formats for compression and/or extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    /// Standard ZIP archive (`.zip`) — pure Rust.
    Zip,
    /// 7-Zip archive (`.7z`) — built-in libarchive.
    SevenZip,
    /// RAR / RAR5 archive (`.rar`) — extraction via built-in libarchive.
    Rar,
    /// ISO 9660 disc image (`.iso`) — built-in libarchive.
    Iso,
    /// Gzip-compressed tar archive (`.tar.gz` / `.tgz`).
    TarGz,
    /// Zstandard-compressed tar archive (`.tar.zst` / `.tzst`).
    TarZst,
    /// XZ-compressed tar archive (`.tar.xz` / `.txz`).
    TarXz,
    /// Bzip2-compressed tar archive (`.tar.bz2` / `.tbz2`).
    TarBz2,
    /// Uncompressed tar archive (`.tar`).
    Tar,
    /// Windows Cabinet archive (`.cab`) — extraction only.
    Cab,
}

impl ArchiveFormat {
    /// All formats supported for creating new archives (shown in Compress dialog).
    #[must_use]
    pub const fn creatable_formats() -> &'static [Self] {
        &[
            Self::Zip,
            Self::SevenZip,
            Self::TarZst,
            Self::TarGz,
            Self::TarXz,
            Self::TarBz2,
            Self::Tar,
            Self::Iso,
        ]
    }

    /// Canonical file extension (without leading dot).
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZip => "7z",
            Self::Rar => "rar",
            Self::Iso => "iso",
            Self::TarGz => "tar.gz",
            Self::TarZst => "tar.zst",
            Self::TarXz => "tar.xz",
            Self::TarBz2 => "tar.bz2",
            Self::Tar => "tar",
            Self::Cab => "cab",
        }
    }

    /// Human-readable label shown in the accessible Compress dialog.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Zip => "ZIP (.zip) — Universal",
            Self::SevenZip => "7-Zip (.7z) — High compression",
            Self::TarZst => "TAR + Zstd (.tar.zst) — Fast modern",
            Self::TarGz => "TAR + Gzip (.tar.gz) — Cross-platform",
            Self::TarXz => "TAR + XZ (.tar.xz) — Maximum ratio",
            Self::TarBz2 => "TAR + Bzip2 (.tar.bz2)",
            Self::Tar => "TAR (.tar) — Uncompressed bundle",
            Self::Iso => "ISO Image (.iso) — Optical disc image",
            Self::Rar => "RAR (.rar) — Extract only",
            Self::Cab => "CAB (.cab) — Extract only",
        }
    }
}

/// User-selectable compression level in the Compress dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompressionLevel {
    /// No compression (store only, fastest).
    Store,
    /// Fast compression.
    Fast,
    /// Balanced default compression.
    #[default]
    Normal,
    /// Maximum compression ratio (smallest output).
    Maximum,
}

impl CompressionLevel {
    /// Ordered list of compression levels for UI combo boxes.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[Self::Store, Self::Fast, Self::Normal, Self::Maximum]
    }

    /// Human-readable label for UI combo boxes.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Store => "Store (No compression)",
            Self::Fast => "Fast",
            Self::Normal => "Normal (Default)",
            Self::Maximum => "Maximum (Smallest size)",
        }
    }
}

/// Detects the archive format from a file path's extension(s), case-insensitively.
#[must_use]
pub fn detect_archive_format(path: &Path) -> Option<ArchiveFormat> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Some(ArchiveFormat::TarGz)
    } else if name.ends_with(".tar.zst") || name.ends_with(".tzst") {
        Some(ArchiveFormat::TarZst)
    } else if name.ends_with(".tar.xz") || name.ends_with(".txz") {
        Some(ArchiveFormat::TarXz)
    } else if name.ends_with(".tar.bz2") || name.ends_with(".tbz2") {
        Some(ArchiveFormat::TarBz2)
    } else if name.ends_with(".zip") {
        Some(ArchiveFormat::Zip)
    } else if name.ends_with(".7z") {
        Some(ArchiveFormat::SevenZip)
    } else if name.ends_with(".rar") {
        Some(ArchiveFormat::Rar)
    } else if name.ends_with(".iso") {
        Some(ArchiveFormat::Iso)
    } else if name.ends_with(".tar") {
        Some(ArchiveFormat::Tar)
    } else if name.ends_with(".cab") {
        Some(ArchiveFormat::Cab)
    } else {
        None
    }
}

/// Returns `true` if `path` has a supported archive extension (`.zip`, `.7z`, `.rar`, `.iso`, `.tar.*`, `.cab`).
#[must_use]
pub fn is_archive_path(path: &Path) -> bool {
    detect_archive_format(path).is_some()
}

/// Compresses `sources` into `dest_path` using the selected `format` and `level`.
pub fn compress_archive(
    sources: &[PathBuf],
    dest_path: &Path,
    format: ArchiveFormat,
    level: CompressionLevel,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    compress_archive_with_password(sources, dest_path, format, level, None, cancel, on_progress)
}

/// Compresses `sources` into `dest_path`, applying AES-256 encryption when `password` is
/// supplied for [`ArchiveFormat::Zip`].
pub fn compress_archive_with_password(
    sources: &[PathBuf],
    dest_path: &Path,
    format: ArchiveFormat,
    level: CompressionLevel,
    password: Option<&str>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    if sources.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no source files selected").into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "compression cancelled").into());
    }

    let pw = password.filter(|p| !p.is_empty());
    match format {
        ArchiveFormat::Zip => {
            compress_to_zip_with_level(sources, dest_path, level, pw, cancel, on_progress)
        }
        ArchiveFormat::Rar => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Creating .rar archives requires proprietary WinRAR; choose .7z, .zip, or .tar.zst instead",
        )
        .into()),
        ArchiveFormat::Cab => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Creating .cab archives is not supported; choose .7z or .zip instead",
        )
        .into()),
        ArchiveFormat::SevenZip
        | ArchiveFormat::Iso
        | ArchiveFormat::TarGz
        | ArchiveFormat::TarZst
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarBz2
        | ArchiveFormat::Tar => {
            if pw.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Choose ZIP (.zip) to use an archive password",
                )
                .into());
            }
            compress_with_libarchive(sources, dest_path, format, level, cancel, on_progress)
        }
    }
}

/// Extracts any supported archive (`.zip`, `.7z`, `.rar`, `.iso`, `.tar.*`, `.cab`) into `dest_dir`.
pub fn extract_archive(
    archive_path: &Path,
    dest_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    extract_archive_with_password(archive_path, dest_dir, None, cancel, on_progress)
}

/// Extracts any supported archive, using `password` for AES/ZipCrypto-encrypted `.zip` files.
pub fn extract_archive_with_password(
    archive_path: &Path,
    dest_dir: &Path,
    password: Option<&str>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "extraction cancelled").into());
    }
    let fmt = detect_archive_format(archive_path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("unsupported archive format: {}", archive_path.display()),
        )
    })?;

    match fmt {
        ArchiveFormat::Zip => extract_zip_with_password(
            archive_path,
            dest_dir,
            password.filter(|p| !p.is_empty()),
            cancel,
            on_progress,
        ),
        _ if password.is_some_and(|p| !p.is_empty()) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Passwords work only for ZIP archives. Clear the password to extract this archive",
        )
        .into()),
        _ => extract_with_libarchive(archive_path, dest_dir, cancel, on_progress),
    }
}

/// Compresses `sources` (files and/or directories) into `dest_zip` at Normal compression.
pub fn compress_to_zip(
    sources: &[PathBuf],
    dest_zip: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    compress_to_zip_with_level(
        sources,
        dest_zip,
        CompressionLevel::Normal,
        None,
        cancel,
        on_progress,
    )
}

fn compress_to_zip_with_level(
    sources: &[PathBuf],
    dest_zip: &Path,
    level: CompressionLevel,
    password: Option<&str>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    let plan = plan_inputs(sources, cancel)?;
    let mut output = new_output(dest_zip)?;
    let mut writer = ZipWriter::new(output.as_file_mut());
    let mut options = match level {
        CompressionLevel::Store => {
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
        }
        CompressionLevel::Fast => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1)),
        CompressionLevel::Normal => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6)),
        CompressionLevel::Maximum => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(9)),
    };
    if let Some(pw) = password {
        options = options.with_aes_encryption(AesMode::Aes256, pw);
    }
    let total = plan.len();
    let mut done = 0usize;

    for (disk_path, zip_name) in &plan {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "zip cancelled").into());
        }
        let metadata = fs::metadata(disk_path)?;
        let options = zip_time(&metadata).map_or(options, |time| options.last_modified_time(time));
        if metadata.is_dir() {
            let dir_entry = if zip_name.ends_with('/') {
                zip_name.clone()
            } else {
                format!("{zip_name}/")
            };
            writer
                .add_directory(dir_entry, options)
                .map_err(zip_err_to_core)?;
        } else {
            let mut src_file = File::open(disk_path)?;
            let large = src_file.metadata()?.len() >= u64::from(u32::MAX);
            writer
                .start_file(zip_name, options.large_file(large))
                .map_err(zip_err_to_core)?;
            copy_cancellable(&mut src_file, &mut writer, cancel)?;
        }
        done += 1;
        on_progress(done, total);
    }

    writer.finish().map_err(zip_err_to_core)?;
    check_cancelled(cancel)?;
    output.persist_noclobber(dest_zip).map_err(|e| e.error)?;
    Ok(done)
}

fn check_cancelled(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "archive operation cancelled",
        ));
    }
    Ok(())
}

fn copy_cancellable(
    reader: &mut impl Read,
    writer: &mut impl Write,
    cancel: &AtomicBool,
) -> io::Result<u64> {
    let mut buf = [0u8; 64 * 1024];
    let mut copied = 0u64;
    loop {
        check_cancelled(cancel)?;
        let n = match reader.read(&mut buf) {
            Ok(0) => return Ok(copied),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        writer.write_all(&buf[..n])?;
        copied += n as u64;
    }
}

fn ensure_available(path: &Path) -> io::Result<()> {
    if path.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "{} already exists. Choose another name or folder.",
                path.display()
            ),
        ));
    }
    Ok(())
}

// Write on the same volume. A failed operation never truncates an existing file or
// publishes a partly written archive. persist_noclobber also covers a concurrent create.
fn new_output(path: &Path) -> io::Result<NamedTempFile> {
    ensure_available(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    NamedTempFile::new_in(parent)
}

fn plan_inputs(sources: &[PathBuf], cancel: &AtomicBool) -> CoreResult<Vec<(PathBuf, String)>> {
    let mut plan = Vec::new();
    let mut roots = HashSet::new();
    for src in sources {
        let base_name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no filename"))?;
        if !roots.insert(base_name.to_lowercase()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Two selected items are both named {base_name}"),
            )
            .into());
        }
        collect_zip_inputs(src, &base_name, &mut plan, cancel)?;
    }
    Ok(plan)
}

pub(crate) fn zip_time(metadata: &Metadata) -> Option<zip::DateTime> {
    let local = local_calendar(metadata.last_write_time())?;
    zip::DateTime::from_date_and_time(
        local.wYear,
        local.wMonth as u8,
        local.wDay as u8,
        local.wHour as u8,
        local.wMinute as u8,
        local.wSecond as u8,
    )
    .ok()
}

pub(crate) fn zip_entry_modified<R: Read>(entry: &ZipFile<'_, R>) -> Option<SystemTime> {
    let exact = entry.extra_data_fields().find_map(|field| match field {
        ExtraField::ExtendedTimestamp(times) => times.mod_time(),
        _ => None,
    });
    if let Some(seconds) = exact {
        return SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(seconds.into()));
    }
    let time = entry.last_modified()?;
    let local = SYSTEMTIME {
        wYear: time.year(),
        wMonth: time.month().into(),
        wDay: time.day().into(),
        wHour: time.hour().into(),
        wMinute: time.minute().into(),
        wSecond: time.second().into(),
        ..SYSTEMTIME::default()
    };
    utc_from_local_calendar(&local).and_then(system_time_from_filetime)
}

fn writer_format(format: ArchiveFormat, level: CompressionLevel) -> CoreResult<WriterFormat> {
    use CompressionLevel::{Fast, Maximum, Normal, Store};
    let tar = |filter, options| WriterFormat {
        container: s!("archive_write_set_format_pax_restricted"),
        filter,
        options,
    };
    Ok(match format {
        ArchiveFormat::SevenZip => WriterFormat {
            container: s!("archive_write_set_format_7zip"),
            filter: None,
            options: Some(match level {
                Store => s!("compression=store"),
                Fast => s!("compression-level=1"),
                Normal => s!("compression-level=5"),
                Maximum => s!("compression-level=9"),
            }),
        },
        ArchiveFormat::Iso => WriterFormat {
            container: s!("archive_write_set_format_iso9660"),
            filter: None,
            options: None,
        },
        ArchiveFormat::Tar => tar(None, None),
        ArchiveFormat::TarZst => tar(
            Some(s!("archive_write_add_filter_zstd")),
            Some(match level {
                Store | Fast => s!("compression-level=1"),
                Normal => s!("compression-level=3"),
                Maximum => s!("compression-level=19"),
            }),
        ),
        ArchiveFormat::TarGz | ArchiveFormat::TarXz | ArchiveFormat::TarBz2 => tar(
            Some(match format {
                ArchiveFormat::TarGz => s!("archive_write_add_filter_gzip"),
                ArchiveFormat::TarXz => s!("archive_write_add_filter_xz"),
                _ => s!("archive_write_add_filter_bzip2"),
            }),
            Some(match level {
                Store | Fast => s!("compression-level=1"),
                Normal => s!("compression-level=6"),
                Maximum => s!("compression-level=9"),
            }),
        ),
        ArchiveFormat::Zip | ArchiveFormat::Rar | ArchiveFormat::Cab => {
            return Err(io::Error::from(io::ErrorKind::Unsupported).into())
        }
    })
}

fn compress_with_libarchive(
    sources: &[PathBuf],
    dest_path: &Path,
    format: ArchiveFormat,
    level: CompressionLevel,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    let plan = plan_inputs(sources, cancel)?;
    let output = new_output(dest_path)?.into_temp_path();
    let mut writer = ArchiveWriter::create(&output, &writer_format(format, level)?)?;
    let total = plan.len();
    for (index, (disk_path, name)) in plan.iter().enumerate() {
        check_cancelled(cancel)?;
        let metadata = fs::metadata(disk_path)?;
        let modified = metadata.modified().ok();
        if metadata.is_dir() {
            writer.start_entry(name, true, 0, modified)?;
        } else {
            let source = File::open(disk_path)?;
            let size = source.metadata()?.len();
            writer.start_entry(name, false, size, modified)?;
            let copied = copy_cancellable(&mut source.take(size), &mut writer, cancel)
                .map_err(|err| explain_unwritable_name(err, name))?;
            if copied != size {
                return Err(io::Error::other(format!(
                    "{} changed while it was being archived",
                    disk_path.display()
                ))
                .into());
            }
        }
        on_progress(index + 1, total);
    }
    writer.finish()?;
    if format == ArchiveFormat::Iso {
        verify_entry_names(&output, &plan, cancel)?;
    }
    check_cancelled(cancel)?;
    output.persist_noclobber(dest_path).map_err(|e| e.error)?;
    Ok(total)
}

fn unwritable_name(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("This format cannot store the name {name}. Choose ZIP or 7z instead"),
    )
}

fn explain_unwritable_name(err: io::Error, name: &str) -> io::Error {
    if err.kind() == io::ErrorKind::WriteZero {
        unwritable_name(name)
    } else {
        err
    }
}

fn verify_entry_names(
    archive: &Path,
    plan: &[(PathBuf, String)],
    cancel: &AtomicBool,
) -> io::Result<()> {
    let mut reader = ArchiveReader::open(archive)?;
    let mut stored = HashSet::new();
    while let Some(entry) = reader.next_entry()? {
        check_cancelled(cancel)?;
        stored.insert(
            entry
                .path
                .to_string_lossy()
                .trim_end_matches('/')
                .to_lowercase(),
        );
    }
    match plan
        .iter()
        .find(|(_, name)| !stored.contains(&name.to_lowercase()))
    {
        Some((_, name)) => Err(unwritable_name(name)),
        None => Ok(()),
    }
}

/// Extracted files waiting next to their targets until the whole archive has been read.
#[derive(Default)]
struct Staging(HashMap<String, (TempPath, PathBuf)>);

impl Staging {
    fn add(
        &mut self,
        reader: &mut impl Read,
        target: PathBuf,
        modified: Option<SystemTime>,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let mut file = new_output(&target)?;
        copy_cancellable(reader, file.as_file_mut(), cancel)?;
        if let Some(time) = modified {
            let _ = file.as_file().set_modified(time);
        }
        let staged = (file.into_temp_path(), target);
        match self.0.entry(staged.1.to_string_lossy().to_lowercase()) {
            Entry::Occupied(existing) if existing.get().1 != staged.1 => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "The archive contains two names that Windows treats as the same: {}",
                        staged.1.display()
                    ),
                ))
            }
            Entry::Occupied(mut existing) => {
                existing.insert(staged);
            }
            Entry::Vacant(slot) => {
                slot.insert(staged);
            }
        }
        Ok(())
    }

    fn publish(self) -> io::Result<()> {
        for (file, target) in self.0.into_values() {
            file.persist_noclobber(target).map_err(|e| e.error)?;
        }
        Ok(())
    }
}

fn resolve_target(dest_dir: &Path, entry_name: &OsStr) -> io::Result<PathBuf> {
    let mut target = dest_dir.to_path_buf();
    for part in Path::new(entry_name).components() {
        match part {
            Component::Normal(name) if !name.to_string_lossy().contains(':') => target.push(name),
            Component::CurDir => continue,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "unsafe archive entry path rejected: {}",
                        entry_name.to_string_lossy()
                    ),
                ))
            }
        }
        if fs::symlink_metadata(&target).is_ok_and(|metadata| is_link(&metadata)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Cannot extract through a link: {}", target.display()),
            ));
        }
    }
    Ok(target)
}

fn extract_with_libarchive(
    archive_path: &Path,
    dest_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    let mut reader = ArchiveReader::open(archive_path)?;
    let mut staging = Staging::default();
    let mut extracted = 0usize;
    fs::create_dir_all(dest_dir)?;
    while let Some(entry) = reader.next_entry()? {
        check_cancelled(cancel)?;
        let name = entry.path.to_string_lossy();
        if entry.encrypted {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This archive is protected with a password. OxiPlorer opens passwords only for ZIP archives",
            )
            .into());
        }
        let target = resolve_target(dest_dir, &entry.path)?;
        match entry.kind {
            EntryKind::Directory => fs::create_dir_all(&target)?,
            EntryKind::File => staging.add(&mut reader, target, entry.modified, cancel)?,
            EntryKind::Link | EntryKind::Other => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("Cannot extract a link or special file: {name}"),
                )
                .into())
            }
        }
        extracted += 1;
    }
    check_cancelled(cancel)?;
    staging.publish()?;
    on_progress(extracted, extracted);
    Ok(extracted)
}

/// Extracts `zip_path` into `dest_dir`, rejecting any Zip-Slip path traversal entries.
///
/// Returns the number of entries extracted.
pub fn extract_zip(
    zip_path: &Path,
    dest_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    extract_zip_with_password(zip_path, dest_dir, None, cancel, on_progress)
}

fn extract_zip_with_password(
    zip_path: &Path,
    dest_dir: &Path,
    password: Option<&str>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    fs::create_dir_all(dest_dir)?;
    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file).map_err(zip_err_to_core)?;
    let total = archive.len();
    let mut extracted = 0usize;
    // Close each staging file promptly. Only publish after all entries have
    // been read successfully, including the ZIP reader's integrity checks.
    let mut staging = Staging::default();

    for i in 0..total {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "extract cancelled").into());
        }
        let mut entry = match password {
            Some(pw) => archive
                .by_index_decrypt(i, pw.as_bytes())
                .map_err(zip_err_to_core)?,
            None => archive.by_index(i).map_err(zip_err_to_core)?,
        };
        let Some(rel) = entry.enclosed_name() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe zip entry path rejected: {}", entry.name()),
            )
            .into());
        };
        let out_path = resolve_target(dest_dir, rel.as_os_str())?;
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            let modified = zip_entry_modified(&entry);
            staging.add(&mut entry, out_path, modified, cancel)?;
        }
        extracted += 1;
        on_progress(extracted, total);
    }

    check_cancelled(cancel)?;
    staging.publish()?;
    Ok(extracted)
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn collect_zip_inputs(
    disk_path: &Path,
    rel_prefix: &str,
    out: &mut Vec<(PathBuf, String)>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancel)?;
    let meta = fs::symlink_metadata(disk_path)?;
    if is_link(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("Cannot archive a link: {}", disk_path.display()),
        ));
    }
    if meta.is_dir() {
        let mut had_child = false;
        for entry in fs::read_dir(disk_path)? {
            let entry = entry?;
            had_child = true;
            let name = entry.file_name().to_string_lossy().into_owned();
            let next_rel = format!("{rel_prefix}/{name}");
            collect_zip_inputs(&entry.path(), &next_rel, out, cancel)?;
        }
        if !had_child {
            out.push((disk_path.to_path_buf(), rel_prefix.to_string()));
        }
    } else if meta.is_file() {
        out.push((disk_path.to_path_buf(), rel_prefix.to_string()));
    }
    Ok(())
}

fn zip_err_to_core(err: zip::result::ZipError) -> CoreError {
    CoreError::Io(io::Error::other(err.to_string()))
}
