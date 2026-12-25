//! Multi-format archive compression and extraction (`.zip`, `.7z`, `.rar`, `.iso`,
//! `.tar.gz`, `.tar.zst`, `.tar.xz`, `.tar.bz2`, `.tar`, `.cab`) with Zip-Slip protection
//! and cooperative cancellation.
//!
//! `.zip` uses the pure-Rust `zip` crate; `.7z`, `.rar` (extract), `.iso`, `.tar.*`, and `.cab`
//! use Windows 11's built-in `System32\tar.exe` (`bsdtar`/`libarchive`) with `CREATE_NO_WINDOW`.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::NamedTempFile;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use zip::write::SimpleFileOptions;
use zip::{AesMode, CompressionMethod, ZipArchive, ZipWriter};

use crate::{CoreError, CoreResult};

#[cfg(windows)]
const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;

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
            compress_with_bsdtar(sources, dest_path, format, level, cancel, on_progress)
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
        _ => extract_with_bsdtar(archive_path, dest_dir, cancel, on_progress),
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
    let mut plan: Vec<(PathBuf, String)> = Vec::new();
    for src in sources {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "zip cancelled").into());
        }
        let base_name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no filename"))?;
        collect_zip_inputs(src, &base_name, &mut plan, cancel)?;
    }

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
        if disk_path.is_dir() {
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
) -> io::Result<()> {
    let mut buf = [0u8; 64 * 1024];
    loop {
        check_cancelled(cancel)?;
        let n = match reader.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        writer.write_all(&buf[..n])?;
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

fn system_bsdtar_path() -> PathBuf {
    let sys_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let native = sys_root.join("System32").join("tar.exe");
    if native.is_file() {
        native
    } else {
        PathBuf::from("tar.exe")
    }
}

fn bsdtar_command() -> Command {
    let mut cmd = Command::new(system_bsdtar_path());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW_FLAG);
    cmd
}

fn compress_with_bsdtar(
    sources: &[PathBuf],
    dest_path: &Path,
    format: ArchiveFormat,
    level: CompressionLevel,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    let output = new_output(dest_path)?.into_temp_path();
    let base_dir = sources[0]
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let mut cmd = bsdtar_command();
    cmd.arg("-c");
    match format {
        ArchiveFormat::SevenZip => {
            cmd.arg("--format").arg("7zip");
            let lvl = match level {
                CompressionLevel::Store => "compression-level=0",
                CompressionLevel::Fast => "compression-level=1",
                CompressionLevel::Normal => "compression-level=5",
                CompressionLevel::Maximum => "compression-level=9",
            };
            cmd.arg("--options").arg(lvl);
        }
        ArchiveFormat::Iso => {
            cmd.arg("--format").arg("iso9660");
        }
        ArchiveFormat::TarGz => {
            cmd.arg("-z");
        }
        ArchiveFormat::TarZst => {
            cmd.arg("--zstd");
        }
        ArchiveFormat::TarXz => {
            cmd.arg("-J");
        }
        ArchiveFormat::TarBz2 => {
            cmd.arg("-j");
        }
        ArchiveFormat::Tar => {}
        _ => {}
    }

    cmd.arg("-f").arg(&output);
    cmd.arg("-C").arg(base_dir).arg("--");
    for src in sources {
        if let Ok(rel) = src.strip_prefix(base_dir) {
            cmd.arg(rel);
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Select files from a single folder for this archive format",
            )
            .into());
        }
    }

    let out = cmd.output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::other(if stderr.is_empty() {
            format!("archive creation failed with status {}", out.status)
        } else {
            stderr
        })
        .into());
    }
    on_progress(sources.len(), sources.len());
    check_cancelled(cancel)?;
    output.persist_noclobber(dest_path).map_err(|e| e.error)?;
    Ok(sources.len())
}

fn extract_with_bsdtar(
    archive_path: &Path,
    dest_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, usize),
) -> CoreResult<usize> {
    check_cancelled(cancel)?;
    // Pre-scan archive member paths to prevent Zip-Slip, ADS, and link traversal.
    let list_out = bsdtar_command().arg("-tf").arg(archive_path).output()?;
    if !list_out.status.success() {
        let stderr = String::from_utf8_lossy(&list_out.stderr).trim().to_string();
        return Err(io::Error::other(if stderr.is_empty() {
            format!("failed to inspect archive: {}", archive_path.display())
        } else {
            stderr
        })
        .into());
    }
    let listing = String::from_utf8_lossy(&list_out.stdout);
    let mut entry_count = 0usize;
    for raw_line in listing.lines() {
        check_cancelled(cancel)?;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = Path::new(trimmed);
        let mut output = dest_dir.to_path_buf();
        for comp in p.components() {
            match comp {
                Component::Normal(name) if !name.to_string_lossy().contains(':') => {
                    output.push(name);
                }
                Component::CurDir => continue,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unsafe archive entry path rejected: {trimmed}"),
                    )
                    .into());
                }
            }
            if let Ok(meta) = fs::symlink_metadata(&output) {
                if is_link(&meta) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Cannot extract through a link: {}", output.display()),
                    )
                    .into());
                }
            }
        }
        if !output.is_dir() {
            ensure_available(&output)?;
        }
        entry_count += 1;
    }

    check_cancelled(cancel)?;
    fs::create_dir_all(dest_dir)?;
    let out = bsdtar_command()
        .arg("-xkf")
        .arg(archive_path)
        .arg("-C")
        .arg(dest_dir)
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::other(if stderr.is_empty() {
            format!("archive extraction failed with status {}", out.status)
        } else {
            stderr
        })
        .into());
    }
    let count = entry_count.max(1);
    on_progress(count, count);
    Ok(count)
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
    let mut staged = Vec::new();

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
        let mut out_path = dest_dir.to_path_buf();
        for part in rel.components() {
            match part {
                Component::Normal(name) if !name.to_string_lossy().contains(':') => {
                    out_path.push(name)
                }
                Component::CurDir => continue,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Unsupported archive entry name",
                    )
                    .into())
                }
            }
            if let Ok(metadata) = fs::symlink_metadata(&out_path) {
                if is_link(&metadata) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Cannot extract through a link: {}", out_path.display()),
                    )
                    .into());
                }
            }
        }
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            let mut tmp = new_output(&out_path)?;
            copy_cancellable(&mut entry, tmp.as_file_mut(), cancel)?;
            staged.push((tmp.into_temp_path(), out_path));
        }
        extracted += 1;
        on_progress(extracted, total);
    }

    check_cancelled(cancel)?;
    for (file, path) in staged {
        file.persist_noclobber(path).map_err(|e| e.error)?;
    }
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
