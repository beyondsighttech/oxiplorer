//! Authenticated AES-256-GCM file and folder vault (`.oxivault`).
//!
//! Supports two protection modes:
//! - [`VaultMode::Password`]: Argon2id key derivation from a user-supplied password.
//! - [`VaultMode::WindowsPin`]: Random 256-bit key wrapped by Windows DPAPI (`CryptProtectData`),
//!   unlocked only after interactive Windows Hello / PIN / Windows Password verification.

use std::fs::{self, File};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::{CoreError, CoreResult};

const VAULT_MAGIC: &[u8; 8] = b"OXIVAULT";
const VAULT_VERSION: u8 = 1;
const MODE_PASSWORD: u8 = 0x01;
const MODE_WINDOWS_PIN: u8 = 0x02;

const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

/// Protection mode recorded in a `.oxivault` file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultMode {
    /// Protected with a custom password hashed via Argon2id.
    Password,
    /// Protected with the current Windows user's PIN / Password (Windows Hello + DPAPI).
    WindowsPin,
}

/// Returns `true` if `path` has the `.oxivault` extension (case-insensitive).
#[must_use]
pub fn is_vault_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("oxivault"))
}

/// Inspects a `.oxivault` file header and returns its [`VaultMode`].
pub fn detect_vault_mode(vault_path: &Path) -> CoreResult<VaultMode> {
    let mut file = File::open(vault_path)?;
    let mut hdr = [0u8; 10];
    file.read_exact(&mut hdr)?;
    if &hdr[..8] != VAULT_MAGIC {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "not a valid OxiPlorer vault").into(),
        );
    }
    if hdr[8] != VAULT_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("unsupported vault version: {}", hdr[8]),
        )
        .into());
    }
    match hdr[9] {
        MODE_PASSWORD => Ok(VaultMode::Password),
        MODE_WINDOWS_PIN => Ok(VaultMode::WindowsPin),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown vault mode: {other}"),
        )
        .into()),
    }
}

/// Encrypts a file or folder into `<source>.oxivault` using Argon2id + AES-256-GCM.
///
/// If `remove_original` is `true`, removes the unencrypted source after the vault file is safely written.
pub fn lock_to_vault(source: &Path, password: &str, remove_original: bool) -> CoreResult<PathBuf> {
    if password.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "password cannot be empty").into());
    }
    let payload = pack_source_to_zip_bytes(source)?;

    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    fill_random(&mut salt)?;
    fill_random(&mut nonce_bytes)?;

    let key = derive_key_argon2id(password.as_bytes(), &salt)?;
    let ciphertext = encrypt_aes256_gcm(&key, &nonce_bytes, &payload)?;

    let vault_path = vault_output_path(source)?;
    let mut out = File::create(&vault_path)?;
    out.write_all(VAULT_MAGIC)?;
    out.write_all(&[VAULT_VERSION, MODE_PASSWORD])?;
    out.write_all(&salt)?;
    out.write_all(&nonce_bytes)?;
    out.write_all(&ciphertext)?;
    out.sync_all()?;

    if remove_original {
        remove_source_path(source)?;
    }
    Ok(vault_path)
}

/// Encrypts a file or folder into `<source>.oxivault` using a caller-supplied 256-bit key
/// whose wrapped blob (e.g. from Windows DPAPI `CryptProtectData`) is stored in the header.
pub fn lock_to_vault_with_wrapped_key(
    source: &Path,
    raw_key: &[u8; KEY_LEN],
    wrapped_key: &[u8],
    remove_original: bool,
) -> CoreResult<PathBuf> {
    let payload = pack_source_to_zip_bytes(source)?;
    let mut nonce_bytes = [0u8; NONCE_LEN];
    fill_random(&mut nonce_bytes)?;
    let ciphertext = encrypt_aes256_gcm(raw_key, &nonce_bytes, &payload)?;

    let vault_path = vault_output_path(source)?;
    let mut out = File::create(&vault_path)?;
    out.write_all(VAULT_MAGIC)?;
    out.write_all(&[VAULT_VERSION, MODE_WINDOWS_PIN])?;
    let wrapped_len = u32::try_from(wrapped_key.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "wrapped key too large"))?;
    out.write_all(&wrapped_len.to_le_bytes())?;
    out.write_all(wrapped_key)?;
    out.write_all(&nonce_bytes)?;
    out.write_all(&ciphertext)?;
    out.sync_all()?;

    if remove_original {
        remove_source_path(source)?;
    }
    Ok(vault_path)
}

/// Reads the DPAPI-wrapped key blob from a [`VaultMode::WindowsPin`] `.oxivault` file.
pub fn read_vault_wrapped_key(vault_path: &Path) -> CoreResult<Vec<u8>> {
    let raw = fs::read(vault_path)?;
    if raw.len() < 14 || &raw[..8] != VAULT_MAGIC || raw[8] != VAULT_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid vault header").into());
    }
    if raw[9] != MODE_WINDOWS_PIN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "vault is password-protected, not Windows PIN-protected",
        )
        .into());
    }
    let wrapped_len = u32::from_le_bytes([raw[10], raw[11], raw[12], raw[13]]) as usize;
    let end = 14usize
        .checked_add(wrapped_len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "corrupt wrapped key length"))?;
    if raw.len() < end + NONCE_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated vault file").into());
    }
    Ok(raw[14..end].to_vec())
}

/// Decrypts a password-protected `.oxivault` file into `dest_dir` and returns the restored top-level path.
pub fn unlock_from_vault(
    vault_path: &Path,
    password: &str,
    dest_dir: &Path,
    remove_vault: bool,
) -> CoreResult<PathBuf> {
    let raw = fs::read(vault_path)?;
    let header_len = 10 + SALT_LEN + NONCE_LEN;
    if raw.len() < header_len || &raw[..8] != VAULT_MAGIC || raw[8] != VAULT_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid vault file").into());
    }
    if raw[9] != MODE_PASSWORD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "vault requires Windows PIN/Password unlock",
        )
        .into());
    }
    let salt = &raw[10..10 + SALT_LEN];
    let nonce = &raw[10 + SALT_LEN..header_len];
    let ciphertext = &raw[header_len..];

    let key = derive_key_argon2id(password.as_bytes(), salt)?;
    let plaintext = decrypt_aes256_gcm(&key, nonce, ciphertext)?;
    let restored = unpack_zip_bytes(&plaintext, dest_dir)?;

    if remove_vault {
        let _ = fs::remove_file(vault_path);
    }
    Ok(restored)
}

/// Decrypts a Windows-PIN-protected `.oxivault` file using the unwrapped 256-bit key.
pub fn unlock_from_vault_with_key(
    vault_path: &Path,
    raw_key: &[u8; KEY_LEN],
    dest_dir: &Path,
    remove_vault: bool,
) -> CoreResult<PathBuf> {
    let raw = fs::read(vault_path)?;
    if raw.len() < 14 || &raw[..8] != VAULT_MAGIC || raw[8] != VAULT_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid vault file").into());
    }
    if raw[9] != MODE_WINDOWS_PIN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "vault is not Windows PIN-protected",
        )
        .into());
    }
    let wrapped_len = u32::from_le_bytes([raw[10], raw[11], raw[12], raw[13]]) as usize;
    let nonce_start = 14usize
        .checked_add(wrapped_len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "corrupt vault header"))?;
    let ct_start = nonce_start + NONCE_LEN;
    if raw.len() < ct_start {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated vault file").into());
    }
    let nonce = &raw[nonce_start..ct_start];
    let ciphertext = &raw[ct_start..];

    let plaintext = decrypt_aes256_gcm(raw_key, nonce, ciphertext)?;
    let restored = unpack_zip_bytes(&plaintext, dest_dir)?;

    if remove_vault {
        let _ = fs::remove_file(vault_path);
    }
    Ok(restored)
}

/// Generates a cryptographically secure random 256-bit key.
pub fn generate_random_key() -> CoreResult<[u8; KEY_LEN]> {
    let mut key = [0u8; KEY_LEN];
    fill_random(&mut key)?;
    Ok(key)
}

fn fill_random(buf: &mut [u8]) -> CoreResult<()> {
    getrandom::getrandom(buf)
        .map_err(|e| CoreError::Io(io::Error::other(format!("CSPRNG failed: {e}"))))
}

fn derive_key_argon2id(password: &[u8], salt: &[u8]) -> CoreResult<[u8; KEY_LEN]> {
    // 19 MiB memory, 2 iterations, 1 lane — OWASP minimum interactive Argon2id profile.
    let params = Params::new(19 * 1024, 2, 1, Some(KEY_LEN))
        .map_err(|e| CoreError::Io(io::Error::other(format!("argon2 params: {e}"))))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = [0u8; KEY_LEN];
    argon2
        .hash_password_into(password, salt, &mut key)
        .map_err(|e| CoreError::Io(io::Error::other(format!("argon2 kdf: {e}"))))?;
    Ok(key)
}

fn encrypt_aes256_gcm(key: &[u8; KEY_LEN], nonce: &[u8], plaintext: &[u8]) -> CoreResult<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| CoreError::Io(io::Error::other(format!("cipher init: {e}"))))?;
    cipher
        .encrypt(Nonce::from_slice(nonce), plaintext)
        .map_err(|_| CoreError::Io(io::Error::other("encryption failed")))
}

fn decrypt_aes256_gcm(key: &[u8; KEY_LEN], nonce: &[u8], ciphertext: &[u8]) -> CoreResult<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| CoreError::Io(io::Error::other(format!("cipher init: {e}"))))?;
    cipher
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .map_err(|_| {
            CoreError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "decryption failed: wrong password or corrupted vault",
            ))
        })
}

fn vault_output_path(source: &Path) -> CoreResult<PathBuf> {
    let name = source
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no filename"))?;
    let parent = source.parent().unwrap_or_else(|| Path::new("."));
    Ok(parent.join(format!("{}.oxivault", name.to_string_lossy())))
}

fn remove_source_path(source: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(source)?;
    if meta.is_dir() {
        fs::remove_dir_all(source)
    } else {
        fs::remove_file(source)
    }
}

fn pack_source_to_zip_bytes(source: &Path) -> CoreResult<Vec<u8>> {
    let base_name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no filename"))?;
    let mut plan: Vec<(PathBuf, String)> = Vec::new();
    collect_inputs(source, &base_name, &mut plan)?;

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));
        for (disk_path, rel) in &plan {
            if disk_path.is_dir() {
                let dir_entry = if rel.ends_with('/') {
                    rel.clone()
                } else {
                    format!("{rel}/")
                };
                writer
                    .add_directory(dir_entry, opts)
                    .map_err(|e| CoreError::Io(io::Error::other(e.to_string())))?;
            } else {
                writer
                    .start_file(rel, opts)
                    .map_err(|e| CoreError::Io(io::Error::other(e.to_string())))?;
                let mut f = File::open(disk_path)?;
                io::copy(&mut f, &mut writer)?;
            }
        }
        writer
            .finish()
            .map_err(|e| CoreError::Io(io::Error::other(e.to_string())))?;
    }
    Ok(cursor.into_inner())
}

fn unpack_zip_bytes(bytes: &[u8], dest_dir: &Path) -> CoreResult<PathBuf> {
    fs::create_dir_all(dest_dir)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| CoreError::Io(io::Error::other(e.to_string())))?;

    // Determine the top-level entry name and avoid silently overwriting existing files/folders.
    let mut orig_top: Option<std::ffi::OsString> = None;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| CoreError::Io(io::Error::other(e.to_string())))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe vault entry path rejected: {}", entry.name()),
            )
            .into());
        };
        if orig_top.is_none() {
            if let Some(first) = rel.components().next() {
                orig_top = Some(first.as_os_str().to_os_string());
            }
        }
    }

    let renamed_top: Option<(std::ffi::OsString, std::ffi::OsString)> =
        orig_top.as_ref().and_then(|top| {
            let candidate = dest_dir.join(top);
            if !candidate.exists() {
                return None;
            }
            let top_str = top.to_string_lossy();
            let (stem, ext) = match top_str.rfind('.') {
                Some(dot) if dot > 0 && !candidate.is_dir() => (&top_str[..dot], &top_str[dot..]),
                _ => (top_str.as_ref(), ""),
            };
            let mut n = 1u32;
            loop {
                let alt_name = if n == 1 {
                    format!("{stem} (unlocked){ext}")
                } else {
                    format!("{stem} (unlocked {n}){ext}")
                };
                if !dest_dir.join(&alt_name).exists() {
                    return Some((top.clone(), std::ffi::OsString::from(alt_name)));
                }
                n += 1;
            }
        });

    let mut top_result: Option<PathBuf> = None;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| CoreError::Io(io::Error::other(e.to_string())))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe vault entry path rejected: {}", entry.name()),
            )
            .into());
        };
        let mapped_rel = if let Some((ref old_top, ref new_top)) = renamed_top {
            let mut comps = rel.components();
            if comps.next().is_some_and(|c| c.as_os_str() == old_top) {
                let mut pb = PathBuf::from(new_top);
                for rest in comps {
                    pb.push(rest.as_os_str());
                }
                pb
            } else {
                rel
            }
        } else {
            rel
        };
        if top_result.is_none() {
            if let Some(first) = mapped_rel.components().next() {
                top_result = Some(dest_dir.join(first.as_os_str()));
            }
        }
        let out_path = dest_dir.join(&mapped_rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&out_path)?;
            io::copy(&mut entry, &mut out)?;
        }
    }
    Ok(top_result.unwrap_or_else(|| dest_dir.to_path_buf()))
}

fn collect_inputs(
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
            collect_inputs(&entry.path(), &next_rel, out)?;
        }
        if !had_child {
            out.push((disk_path.to_path_buf(), rel_prefix.to_string()));
        }
    } else if meta.is_file() {
        out.push((disk_path.to_path_buf(), rel_prefix.to_string()));
    }
    Ok(())
}
