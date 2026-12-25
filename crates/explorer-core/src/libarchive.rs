//! Bindings to the libarchive library shipped with Windows (`System32\archiveint.dll`).
//!
//! `tar.exe` uses the same library but cannot handle names outside the ANSI code page.

use std::ffi::{c_char, c_int, c_long, c_uint, c_ushort, c_void, CStr, OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{s, w, PCSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

const STATUS_EOF: c_int = 1;
const STATUS_WARN: c_int = -20;
const TYPE_FILE: c_uint = 0o100_000;
const TYPE_DIR: c_uint = 0o040_000;
const READ_BLOCK_SIZE: usize = 64 * 1024;

type Handle = *mut c_void;
type Action = unsafe extern "C" fn(Handle) -> c_int;
type Create = unsafe extern "C" fn() -> Handle;

macro_rules! library {
    ($($name:ident: $ty:ty),+ $(,)?) => {
        struct Library { module: HMODULE, $($name: $ty),+ }
        impl Library {
            fn load() -> windows::core::Result<Self> {
                unsafe {
                    let module = LoadLibraryExW(
                        w!("archiveint.dll"),
                        None,
                        LOAD_LIBRARY_SEARCH_SYSTEM32,
                    )?;
                    Ok(Self {
                        module,
                        $($name: {
                            let name = concat!(stringify!($name), "\0");
                            let address = GetProcAddress(module, PCSTR(name.as_ptr()))
                                .ok_or_else(windows::core::Error::from_win32)?;
                            std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(address)
                        }),+
                    })
                }
            }
        }
    };
}

library! {
    archive_error_string: unsafe extern "C" fn(Handle) -> *const c_char,
    archive_read_new: Create,
    archive_read_free: Action,
    archive_read_support_filter_all: Action,
    archive_read_support_format_all: Action,
    archive_read_set_format_option:
        unsafe extern "C" fn(Handle, *const c_char, *const c_char, *const c_char) -> c_int,
    archive_read_open_filename_w: unsafe extern "C" fn(Handle, *const u16, usize) -> c_int,
    archive_read_next_header: unsafe extern "C" fn(Handle, *mut Handle) -> c_int,
    archive_read_data: unsafe extern "C" fn(Handle, *mut c_void, usize) -> isize,
    archive_write_new: Create,
    archive_write_free: Action,
    archive_write_close: Action,
    archive_write_set_options: unsafe extern "C" fn(Handle, *const c_char) -> c_int,
    archive_write_open_filename_w: unsafe extern "C" fn(Handle, *const u16) -> c_int,
    archive_write_header: unsafe extern "C" fn(Handle, Handle) -> c_int,
    archive_write_data: unsafe extern "C" fn(Handle, *const c_void, usize) -> isize,
    archive_entry_new: Create,
    archive_entry_free: unsafe extern "C" fn(Handle),
    archive_entry_pathname_w: unsafe extern "C" fn(Handle) -> *const u16,
    archive_entry_pathname_utf8: unsafe extern "C" fn(Handle) -> *const c_char,
    archive_entry_pathname: unsafe extern "C" fn(Handle) -> *const c_char,
    archive_entry_filetype: unsafe extern "C" fn(Handle) -> c_ushort,
    archive_entry_hardlink: unsafe extern "C" fn(Handle) -> *const c_char,
    archive_entry_hardlink_w: unsafe extern "C" fn(Handle) -> *const u16,
    archive_entry_is_encrypted: Action,
    archive_entry_mtime_is_set: Action,
    archive_entry_mtime: unsafe extern "C" fn(Handle) -> i64,
    archive_entry_mtime_nsec: unsafe extern "C" fn(Handle) -> c_long,
    archive_entry_copy_pathname_w: unsafe extern "C" fn(Handle, *const u16),
    archive_entry_set_filetype: unsafe extern "C" fn(Handle, c_uint),
    archive_entry_set_perm: unsafe extern "C" fn(Handle, c_ushort),
    archive_entry_set_size: unsafe extern "C" fn(Handle, i64),
    archive_entry_set_mtime: unsafe extern "C" fn(Handle, i64, c_long),
}

unsafe impl Send for Library {}
unsafe impl Sync for Library {}

fn library() -> io::Result<&'static Library> {
    static LIBRARY: OnceLock<Result<Library, String>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| Library::load().map_err(|err| err.to_string()))
        .as_ref()
        .map_err(|err| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!("This Windows version has no archive support for this format: {err}"),
            )
        })
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

unsafe fn read_wide(text: *const u16) -> Option<OsString> {
    if text.is_null() {
        return None;
    }
    let mut len = 0;
    while *text.add(len) != 0 {
        len += 1;
    }
    Some(OsString::from_wide(std::slice::from_raw_parts(text, len)))
}

unsafe fn read_narrow(text: *const c_char) -> Option<OsString> {
    (!text.is_null()).then(|| CStr::from_ptr(text).to_string_lossy().into_owned().into())
}

impl Library {
    fn check(&self, archive: Handle, status: c_int) -> io::Result<()> {
        if status >= STATUS_WARN {
            Ok(())
        } else {
            Err(self.failure(archive))
        }
    }

    fn failure(&self, archive: Handle) -> io::Error {
        let detail = unsafe { read_narrow((self.archive_error_string)(archive)) };
        io::Error::other(detail.map_or_else(
            || "The archive could not be processed".to_string(),
            |text| text.to_string_lossy().into_owned(),
        ))
    }

    unsafe fn call_by_name(&self, name: PCSTR, archive: Handle) -> io::Result<()> {
        let address = GetProcAddress(self.module, name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "This Windows version cannot create archives in this format",
            )
        })?;
        let action = std::mem::transmute::<unsafe extern "system" fn() -> isize, Action>(address);
        self.check(archive, action(archive))
    }
}

/// Kind of an entry found while reading an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    File,
    Directory,
    Link,
    Other,
}

/// Header of an entry found while reading an archive.
#[derive(Debug)]
pub(crate) struct EntryHeader {
    pub(crate) path: OsString,
    pub(crate) kind: EntryKind,
    pub(crate) encrypted: bool,
    pub(crate) modified: Option<SystemTime>,
}

/// Sequential archive reader. [`io::Read`] returns the data of the current entry.
pub(crate) struct ArchiveReader {
    library: &'static Library,
    archive: Handle,
}

impl ArchiveReader {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let library = library()?;
        let reader = Self {
            library,
            archive: unsafe { (library.archive_read_new)() },
        };
        if reader.archive.is_null() {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        let file = wide(path.as_os_str());
        unsafe {
            (library.archive_read_support_filter_all)(reader.archive);
            (library.archive_read_support_format_all)(reader.archive);
            (library.archive_read_set_format_option)(
                reader.archive,
                s!("tar").0.cast(),
                s!("hdrcharset").0.cast(),
                s!("UTF-8").0.cast(),
            );
            library.check(
                reader.archive,
                (library.archive_read_open_filename_w)(
                    reader.archive,
                    file.as_ptr(),
                    READ_BLOCK_SIZE,
                ),
            )?;
        }
        Ok(reader)
    }

    pub(crate) fn next_entry(&mut self) -> io::Result<Option<EntryHeader>> {
        let library = self.library;
        let mut entry = null_mut();
        let status = unsafe { (library.archive_read_next_header)(self.archive, &mut entry) };
        if status == STATUS_EOF {
            return Ok(None);
        }
        library.check(self.archive, status)?;
        unsafe {
            let path = read_wide((library.archive_entry_pathname_w)(entry))
                .or_else(|| read_narrow((library.archive_entry_pathname_utf8)(entry)))
                .or_else(|| read_narrow((library.archive_entry_pathname)(entry)))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "archive entry has no name")
                })?;
            let is_link = !(library.archive_entry_hardlink)(entry).is_null()
                || !(library.archive_entry_hardlink_w)(entry).is_null();
            let kind = match c_uint::from((library.archive_entry_filetype)(entry)) {
                _ if is_link => EntryKind::Link,
                TYPE_FILE => EntryKind::File,
                TYPE_DIR => EntryKind::Directory,
                0o120_000 => EntryKind::Link,
                _ => EntryKind::Other,
            };
            let modified = ((library.archive_entry_mtime_is_set)(entry) != 0)
                .then(|| {
                    let seconds = u64::try_from((library.archive_entry_mtime)(entry)).ok()?;
                    let nanos = u32::try_from((library.archive_entry_mtime_nsec)(entry)).ok()?;
                    UNIX_EPOCH.checked_add(Duration::new(seconds, nanos.min(999_999_999)))
                })
                .flatten();
            Ok(Some(EntryHeader {
                path,
                kind,
                encrypted: (library.archive_entry_is_encrypted)(entry) != 0,
                modified,
            }))
        }
    }
}

impl io::Read for ArchiveReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = unsafe {
            (self.library.archive_read_data)(self.archive, buf.as_mut_ptr().cast(), buf.len())
        };
        usize::try_from(read).map_err(|_| self.library.failure(self.archive))
    }
}

impl Drop for ArchiveReader {
    fn drop(&mut self) {
        unsafe { (self.library.archive_read_free)(self.archive) };
    }
}

/// Container, compression filter and options of a new archive.
pub(crate) struct WriterFormat {
    pub(crate) container: PCSTR,
    pub(crate) filter: Option<PCSTR>,
    pub(crate) options: Option<PCSTR>,
}

/// Sequential archive writer. [`io::Write`] appends data to the current entry.
pub(crate) struct ArchiveWriter {
    library: &'static Library,
    archive: Handle,
}

impl ArchiveWriter {
    pub(crate) fn create(path: &Path, format: &WriterFormat) -> io::Result<Self> {
        let library = library()?;
        let writer = Self {
            library,
            archive: unsafe { (library.archive_write_new)() },
        };
        if writer.archive.is_null() {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        let file = wide(path.as_os_str());
        unsafe {
            library.call_by_name(format.container, writer.archive)?;
            if let Some(filter) = format.filter {
                library.call_by_name(filter, writer.archive)?;
            }
            if let Some(options) = format.options {
                library.check(
                    writer.archive,
                    (library.archive_write_set_options)(writer.archive, options.0.cast()),
                )?;
            }
            library.check(
                writer.archive,
                (library.archive_write_open_filename_w)(writer.archive, file.as_ptr()),
            )?;
        }
        Ok(writer)
    }

    pub(crate) fn start_entry(
        &mut self,
        name: &str,
        is_dir: bool,
        size: u64,
        modified: Option<SystemTime>,
    ) -> io::Result<()> {
        let library = self.library;
        let name = wide(OsStr::new(name));
        let (kind, permissions) = if is_dir {
            (TYPE_DIR, 0o755)
        } else {
            (TYPE_FILE, 0o644)
        };
        let age = modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        unsafe {
            let entry = (library.archive_entry_new)();
            if entry.is_null() {
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            (library.archive_entry_copy_pathname_w)(entry, name.as_ptr());
            (library.archive_entry_set_filetype)(entry, kind);
            (library.archive_entry_set_perm)(entry, permissions);
            (library.archive_entry_set_size)(entry, i64::try_from(size).unwrap_or(i64::MAX));
            if let Some(age) = age {
                (library.archive_entry_set_mtime)(
                    entry,
                    age.as_secs() as i64,
                    age.subsec_nanos() as c_long,
                );
            }
            let status = (library.archive_write_header)(self.archive, entry);
            (library.archive_entry_free)(entry);
            library.check(self.archive, status)
        }
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        let status = unsafe { (self.library.archive_write_close)(self.archive) };
        self.library.check(self.archive, status)
    }
}

impl io::Write for ArchiveWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = unsafe {
            (self.library.archive_write_data)(self.archive, buf.as_ptr().cast(), buf.len())
        };
        usize::try_from(written).map_err(|_| self.library.failure(self.archive))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for ArchiveWriter {
    fn drop(&mut self) {
        unsafe { (self.library.archive_write_free)(self.archive) };
    }
}
