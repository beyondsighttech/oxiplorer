//! Windows `$Recycle.Bin` `$I*` metadata header parser (v1 Vista/Win7 & v2 Win10/11)
//! and volume SID directory enumerator.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::CoreResult;

const HEADER_COMMON_LEN: usize = 24;
const V1_PATH_BYTES: usize = 520; // 260 UTF-16 code units
const MAX_V2_PATH_CHARS: usize = 32_768;

/// Metadata for a single entry inside `$Recycle.Bin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleItem {
    /// Corresponding `$R*` data file or directory inside `$Recycle.Bin`.
    pub recycle_data_path: PathBuf,
    /// `$I*` metadata file path.
    pub recycle_meta_path: PathBuf,
    /// Original full path prior to deletion.
    pub original_path: PathBuf,
    /// Original file size in bytes recorded in the `$I*` header.
    pub file_size: u64,
    /// Deletion timestamp as a raw Windows `FILETIME`.
    pub deleted_ft: u64,
}

/// Parses a Windows `$Recycle.Bin` `$I*` metadata buffer (version 1 or version 2).
///
/// Returns `(original_path, file_size, deleted_ft)`. All bounds are checked so truncated
/// or corrupted buffers return `Err` without panicking.
pub fn parse_recycle_i_file(bytes: &[u8]) -> CoreResult<(PathBuf, u64, u64)> {
    if bytes.len() < HEADER_COMMON_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "recycle metadata header truncated",
        )
        .into());
    }

    let version = read_u64_le(bytes, 0)?;
    let file_size = read_u64_le(bytes, 8)?;
    let deleted_ft = read_u64_le(bytes, 16)?;

    let utf16_bytes = match version {
        1 => {
            let end = HEADER_COMMON_LEN + V1_PATH_BYTES;
            if bytes.len() < end {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "v1 recycle metadata path truncated",
                )
                .into());
            }
            &bytes[HEADER_COMMON_LEN..end]
        }
        2 => {
            if bytes.len() < HEADER_COMMON_LEN + 4 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "v2 recycle path length truncated",
                )
                .into());
            }
            let char_count = read_u32_le(bytes, HEADER_COMMON_LEN)? as usize;
            if char_count == 0 || char_count > MAX_V2_PATH_CHARS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid v2 recycle path length: {char_count}"),
                )
                .into());
            }
            let byte_len = char_count.checked_mul(2).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "path length overflow")
            })?;
            let start = HEADER_COMMON_LEN + 4;
            let end = start
                .checked_add(byte_len)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "path range overflow"))?;
            if bytes.len() < end {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "v2 recycle metadata path truncated",
                )
                .into());
            }
            &bytes[start..end]
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported recycle metadata version: {other}"),
            )
            .into());
        }
    };

    let path_str = decode_utf16_le_nul(utf16_bytes);
    if path_str.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "recycle metadata contains empty original path",
        )
        .into());
    }

    Ok((PathBuf::from(path_str), file_size, deleted_ft))
}

/// Enumerates valid `$I*` + `$R*` recycle pairs inside a `$Recycle.Bin\<SID>` directory.
///
/// Silently skips corrupt/unreadable `$I*` files or orphaned entries missing their `$R*` data.
#[must_use]
pub fn enumerate_recycle_bin_dir(sid_dir: &Path) -> Vec<RecycleItem> {
    let Ok(read_dir) = fs::read_dir(sid_dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in read_dir.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let Some(suffix) = name_str
            .strip_prefix("$I")
            .or_else(|| name_str.strip_prefix("$i"))
        else {
            continue;
        };
        let meta_path = entry.path();
        let data_path = sid_dir.join(format!("$R{suffix}"));
        if !data_path.exists() {
            continue;
        }
        let Ok(bytes) = fs::read(&meta_path) else {
            continue;
        };
        if let Ok((original_path, file_size, deleted_ft)) = parse_recycle_i_file(&bytes) {
            items.push(RecycleItem {
                recycle_data_path: data_path,
                recycle_meta_path: meta_path,
                original_path,
                file_size,
                deleted_ft,
            });
        }
    }
    items
}

/// Removes the `$I*` file that belongs to `data_path` once the `$R*` data itself is gone.
pub fn remove_orphaned_metadata(data_path: &Path) {
    let Some(suffix) = data_path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("$R").or_else(|| name.strip_prefix("$r")))
    else {
        return;
    };
    if matches!(fs::symlink_metadata(data_path), Err(err) if err.kind() == io::ErrorKind::NotFound)
    {
        let _ = fs::remove_file(data_path.with_file_name(format!("$I{suffix}")));
    }
}

fn read_u64_le(bytes: &[u8], offset: usize) -> CoreResult<u64> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "truncated u64"))?;
    let mut arr = [0u8; 8];
    arr.copy_from_slice(slice);
    Ok(u64::from_le_bytes(arr))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> CoreResult<u32> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "truncated u32"))?;
    let mut arr = [0u8; 4];
    arr.copy_from_slice(slice);
    Ok(u32::from_le_bytes(arr))
}

fn decode_utf16_le_nul(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16_lossy(&units)
}
