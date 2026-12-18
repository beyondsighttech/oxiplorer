//! Streaming ZIP compression and extraction with Zip-Slip protection and cooperative cancellation.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::{CoreError, CoreResult};

/// Compresses `sources` (files and/or directories) into `dest_zip`.
///
/// Returns the number of files written. Checks `cancel` cooperatively and invokes
/// `on_progress(completed, total)` after each file.
pub fn compress_to_zip(
    sources: &[PathBuf],
    dest_zip: &Path,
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
        collect_zip_inputs(src, &base_name, &mut plan)?;
    }

    if let Some(parent) = dest_zip.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let file = File::create(dest_zip)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let total = plan.len();
    let mut done = 0usize;

    for (disk_path, zip_name) in &plan {
        if cancel.load(Ordering::Relaxed) {
            drop(writer);
            let _ = fs::remove_file(dest_zip);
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
            writer
                .start_file(zip_name, options)
                .map_err(zip_err_to_core)?;
            let mut src_file = File::open(disk_path)?;
            io::copy(&mut src_file, &mut writer)?;
        }
        done += 1;
        on_progress(done, total);
    }

    writer.finish().map_err(zip_err_to_core)?;
    Ok(done)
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
    fs::create_dir_all(dest_dir)?;
    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file).map_err(zip_err_to_core)?;
    let total = archive.len();
    let mut extracted = 0usize;

    for i in 0..total {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "extract cancelled").into());
        }
        let mut entry = archive.by_index(i).map_err(zip_err_to_core)?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe zip entry path rejected: {}", entry.name()),
            )
            .into());
        };
        let out_path = dest_dir.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&out_path)?;
            io::copy(&mut entry, &mut out_file)?;
        }
        extracted += 1;
        on_progress(extracted, total);
    }

    Ok(extracted)
}

fn collect_zip_inputs(
    disk_path: &Path,
    rel_prefix: &str,
    out: &mut Vec<(PathBuf, String)>,
) -> io::Result<()> {
    let meta = fs::symlink_metadata(disk_path)?;
    if meta.is_dir() {
        let mut had_child = false;
        for entry in fs::read_dir(disk_path)? {
            let entry = entry?;
            had_child = true;
            let name = entry.file_name().to_string_lossy().into_owned();
            let next_rel = format!("{rel_prefix}/{name}");
            collect_zip_inputs(&entry.path(), &next_rel, out)?;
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
