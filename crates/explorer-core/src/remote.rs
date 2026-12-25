//! Async-friendly FTP, FTPS, SFTP, and WebDAV/WebDAVS remote browsing, downloading, and uploading.
//!
//! Uses Windows' built-in `System32\curl.exe` (libcurl with Schannel TLS for FTP/FTPS/WebDAV)
//! and `System32\OpenSSH\sftp.exe` (for SFTP) with `CREATE_NO_WINDOW` so zero console windows
//! ever flash and all network I/O runs off the UI thread.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::CoreResult;

#[cfg(windows)]
const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;

/// Supported remote file-transfer protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteProtocol {
    /// Plain FTP (`ftp://`).
    Ftp,
    /// FTP over TLS (`ftps://`).
    Ftps,
    /// SSH File Transfer Protocol (`sftp://`).
    Sftp,
    /// WebDAV over HTTP (`dav://` / `webdav://`).
    WebDav,
    /// WebDAV over HTTPS (`davs://` / `webdavs://`).
    WebDavs,
}

impl RemoteProtocol {
    /// Canonical URI scheme prefix.
    #[must_use]
    pub const fn scheme(self) -> &'static str {
        match self {
            Self::Ftp => "ftp",
            Self::Ftps => "ftps",
            Self::Sftp => "sftp",
            Self::WebDav => "dav",
            Self::WebDavs => "davs",
        }
    }

    /// Default TCP port for this protocol.
    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Ftp => 21,
            Self::Ftps => 990,
            Self::Sftp => 22,
            Self::WebDav => 80,
            Self::WebDavs => 443,
        }
    }
}

/// Parsed remote location (`ftp://`, `ftps://`, `sftp://`, `dav://`, `davs://`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUrl {
    /// Remote protocol.
    pub protocol: RemoteProtocol,
    /// Hostname or IP address.
    pub host: String,
    /// Optional explicit port.
    pub port: Option<u16>,
    /// Optional username.
    pub username: Option<String>,
    /// Optional password (kept in-memory only; never written into address bar display).
    pub password: Option<String>,
    /// Normalized POSIX remote path starting with `/`.
    pub remote_path: String,
}

impl RemoteUrl {
    /// Display string safe for Address bar and window titles (never exposes password).
    #[must_use]
    pub fn display_url(&self) -> String {
        let mut s = format!("{}://", self.protocol.scheme());
        if let Some(user) = &self.username {
            if !user.is_empty() {
                s.push_str(&percent_encode_segment(user));
                s.push('@');
            }
        }
        push_formatted_host(&mut s, &self.host);
        if let Some(p) = self.port {
            s.push(':');
            s.push_str(&p.to_string());
        }
        if !self.remote_path.starts_with('/') {
            s.push('/');
        }
        s.push_str(&self.remote_path.replace('%', "%25"));
        s
    }

    /// Short title for tab labels.
    #[must_use]
    pub fn display_title(&self) -> String {
        let trimmed = self.remote_path.trim_end_matches('/');
        if let Some(last) = trimmed.rsplit('/').next() {
            if !last.is_empty() {
                return format!("{last} ({})", self.host);
            }
        }
        format!("{}://{}", self.protocol.scheme(), self.host)
    }

    /// Returns the parent directory path, or `None` if already at `/`.
    #[must_use]
    pub fn parent_path(&self) -> Option<String> {
        let trimmed = self.remote_path.trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "/" {
            return None;
        }
        match trimmed.rfind('/') {
            Some(0) => Some("/".to_string()),
            Some(idx) => Some(trimmed[..idx].to_string()),
            None => Some("/".to_string()),
        }
    }

    /// Returns a new [`RemoteUrl`] pointing to a child entry under this directory.
    #[must_use]
    pub fn join_child(&self, name: &str) -> Self {
        let mut next = self.clone();
        let base = next.remote_path.trim_end_matches('/');
        next.remote_path = if base.is_empty() {
            format!("/{name}")
        } else {
            format!("{base}/{name}")
        };
        next
    }

    /// Returns a new [`RemoteUrl`] for the parent directory, if any.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        let parent_path = self.parent_path()?;
        let mut next = self.clone();
        next.remote_path = parent_path;
        Some(next)
    }

    /// Builds the HTTP/FTP URL passed to `curl.exe` (without credentials embedded in CLI URL).
    fn curl_target_url(&self, trailing_slash: bool) -> String {
        let scheme = match self.protocol {
            RemoteProtocol::Ftp => "ftp",
            RemoteProtocol::Ftps => "ftps",
            RemoteProtocol::WebDav => "http",
            RemoteProtocol::WebDavs => "https",
            RemoteProtocol::Sftp => "sftp",
        };
        let mut url = format!("{scheme}://");
        push_formatted_host(&mut url, &self.host);
        if let Some(p) = self.port {
            url.push(':');
            url.push_str(&p.to_string());
        }
        let encoded_path: String = self
            .remote_path
            .split('/')
            .map(percent_encode_segment)
            .collect::<Vec<_>>()
            .join("/");
        if !encoded_path.starts_with('/') {
            url.push('/');
        }
        url.push_str(&encoded_path);
        if trailing_slash && !url.ends_with('/') {
            url.push('/');
        }
        url
    }
}

/// Single entry returned from a remote FTP, SFTP, or WebDAV directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    /// Entry filename (without directory prefix).
    pub name: String,
    /// `true` for directories/collections.
    pub is_dir: bool,
    /// File size in bytes (0 for directories or unknown).
    pub size: u64,
}

/// Parses an `ftp://`, `ftps://`, `sftp://`, `dav://`, `davs://`, `webdav://`, or `webdavs://` URL.
#[must_use]
pub fn parse_remote_url(input: &str) -> Option<RemoteUrl> {
    let trimmed = input.trim();
    let (scheme_raw, rest) = trimmed.split_once("://")?;
    let protocol = match scheme_raw.to_ascii_lowercase().as_str() {
        "ftp" => RemoteProtocol::Ftp,
        "ftps" => RemoteProtocol::Ftps,
        "sftp" => RemoteProtocol::Sftp,
        "dav" | "webdav" => RemoteProtocol::WebDav,
        "davs" | "webdavs" => RemoteProtocol::WebDavs,
        _ => return None,
    };

    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }

    let (userinfo, hostport) = match authority.rfind('@') {
        Some(idx) => (Some(&authority[..idx]), &authority[idx + 1..]),
        None => (None, authority),
    };
    if hostport.is_empty() {
        return None;
    }

    let (username, password) = match userinfo {
        Some(ui) if !ui.is_empty() => match ui.split_once(':') {
            Some((u, p)) => (Some(percent_decode(u)), Some(percent_decode(p))),
            None => (Some(percent_decode(ui)), None),
        },
        _ => (None, None),
    };

    let (host, port) = if let Some(after_bracket) = hostport.strip_prefix('[') {
        // IPv6 literal `[::1]:21`
        let end = after_bracket.find(']')?;
        let h = &after_bracket[..end];
        let p = after_bracket[end + 1..]
            .strip_prefix(':')
            .and_then(|s| s.parse::<u16>().ok());
        (h.to_string(), p)
    } else if let Some((h, p_str)) = hostport.rsplit_once(':') {
        if let Ok(p) = p_str.parse::<u16>() {
            (h.to_string(), Some(p))
        } else {
            (hostport.to_string(), None)
        }
    } else {
        (hostport.to_string(), None)
    };

    if host.is_empty() {
        return None;
    }

    let remote_path = if path_part.is_empty() {
        "/".to_string()
    } else {
        percent_decode(path_part)
    };

    Some(RemoteUrl {
        protocol,
        host,
        port,
        username,
        password,
        remote_path,
    })
}

/// Parses Unix `ls -l` (FTP / SFTP) or DOS/Windows FTP directory listings into [`RemoteEntry`] items.
#[must_use]
pub fn parse_ftp_list(text: &str) -> Vec<RemoteEntry> {
    let mut entries = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("total ") || line.starts_with("sftp>") {
            continue;
        }
        // Unix ls -l format: `drwxr-xr-x 2 user group 4096 Jan 10 12:30 Folder Name`
        let first = line.as_bytes()[0];
        if matches!(first, b'd' | b'-' | b'l') && line.len() > 10 {
            if let Some(entry) = parse_unix_ls_line(line) {
                if is_listable_name(&entry.name) {
                    entries.push(entry);
                }
                continue;
            }
        }
        // Windows/IIS FTP format: `01-10-26  12:30PM       <DIR>          Folder`
        if let Some(entry) = parse_dos_ftp_line(line) {
            if is_listable_name(&entry.name) {
                entries.push(entry);
            }
        }
    }
    entries
}

fn is_listable_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains('/') && !name.contains(char::is_control)
}

/// Turns a name sent by a server into a single file name that Windows accepts, so a download can
/// never leave the chosen folder.
#[must_use]
pub fn local_file_name(remote_name: &str) -> String {
    let cleaned: String = remote_name
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    match cleaned.trim_end_matches(['.', ' ']) {
        "" => "_".to_string(),
        name => name.to_string(),
    }
}

fn parse_unix_ls_line(line: &str) -> Option<RemoteEntry> {
    let is_dir = line.starts_with('d');
    let is_link = line.starts_with('l');
    // Skip first 8 whitespace-delimited fields: perms, links, owner, group, size, mon, day, time/year
    let mut rest = line;
    let mut size = 0u64;
    for field_idx in 0..8 {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        let token = &rest[..end];
        if field_idx == 4 {
            size = token.parse::<u64>().unwrap_or(0);
        }
        rest = &rest[end..];
    }
    let name_raw = rest.trim_start();
    if name_raw.is_empty() {
        return None;
    }
    let name = if is_link {
        name_raw
            .split_once(" -> ")
            .map_or(name_raw, |(left, _)| left)
            .to_string()
    } else {
        name_raw.to_string()
    };
    Some(RemoteEntry {
        name,
        is_dir,
        size: if is_dir { 0 } else { size },
    })
}

fn parse_dos_ftp_line(line: &str) -> Option<RemoteEntry> {
    let mut rest = line;
    // date, time, <DIR> or size, then filename
    for _ in 0..2 {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        rest = &rest[end..];
    }
    rest = rest.trim_start();
    let end = rest.find(char::is_whitespace)?;
    let size_or_dir = &rest[..end];
    let name = rest[end..].trim_start();
    if name.is_empty() {
        return None;
    }
    let is_dir = size_or_dir.eq_ignore_ascii_case("<DIR>");
    let size = if is_dir {
        0
    } else {
        size_or_dir.parse::<u64>().unwrap_or(0)
    };
    Some(RemoteEntry {
        name: name.to_string(),
        is_dir,
        size,
    })
}

/// Parses a WebDAV `PROPFIND` XML multistatus response into [`RemoteEntry`] items,
/// automatically skipping the self directory matching `current_path`.
#[must_use]
pub fn parse_webdav_propfind_xml(xml: &str, current_path: &str) -> Vec<RemoteEntry> {
    let norm_cur = normalize_dav_path(current_path);
    let mut entries = Vec::new();
    let lower = xml.to_ascii_lowercase();
    let mut pos = 0usize;

    while let Some(rel_start) = find_tag_start(&lower[pos..], "response") {
        let start = pos + rel_start;
        let Some(rel_end) = find_tag_end(&lower[start..], "response") else {
            break;
        };
        let block = &xml[start..start + rel_end];
        let block_lower = &lower[start..start + rel_end];
        pos = start + rel_end;

        let Some(href_raw) = extract_tag_text(block, block_lower, "href") else {
            continue;
        };
        let unescaped = unescape_xml_entities(&href_raw);
        let href_path = strip_url_origin(&unescaped);
        let decoded = percent_decode(href_path);
        let norm_href = normalize_dav_path(&decoded);
        if norm_href == norm_cur {
            continue;
        }
        let name = norm_href
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if !is_listable_name(&name) {
            continue;
        }
        let is_dir = block_lower.contains(":collection")
            || block_lower.contains("<collection")
            || decoded.ends_with('/');
        let size = extract_tag_text(block, block_lower, "getcontentlength")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        entries.push(RemoteEntry {
            name,
            is_dir,
            size: if is_dir { 0 } else { size },
        });
    }
    entries
}

/// Lists entries in a remote FTP, FTPS, SFTP, or WebDAV directory.
pub fn list_remote_directory(url: &RemoteUrl) -> CoreResult<Vec<RemoteEntry>> {
    match url.protocol {
        RemoteProtocol::Ftp | RemoteProtocol::Ftps => list_ftp_via_curl(url),
        RemoteProtocol::WebDav | RemoteProtocol::WebDavs => list_webdav_via_curl(url),
        RemoteProtocol::Sftp => list_sftp_via_openssh(url),
    }
}

/// Downloads a remote file from FTP, FTPS, SFTP, or WebDAV to `dest_file` atomically.
pub fn download_remote_file(url: &RemoteUrl, dest_file: &Path) -> CoreResult<()> {
    validate_remote_url(url)?;
    let parent = dest_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    let tmp_path = tmp.into_temp_path();
    match url.protocol {
        RemoteProtocol::Ftp
        | RemoteProtocol::Ftps
        | RemoteProtocol::WebDav
        | RemoteProtocol::WebDavs => {
            let mut cmd = curl_command();
            cmd.arg("-fsSL")
                .arg("--connect-timeout")
                .arg("15")
                .arg("--proto")
                .arg("=ftp,ftps,http,https")
                .arg("--proto-redir")
                .arg("=ftp,ftps,http,https")
                .arg("-o")
                .arg(&tmp_path)
                .arg("--")
                .arg(url.curl_target_url(false));
            run_curl_with_auth(cmd, url, "remote download")?;
        }
        RemoteProtocol::Sftp => {
            let local_str = tmp_path.to_string_lossy();
            reject_control_chars(&local_str, "local destination path")?;
            let remote_escaped = url.remote_path.replace('"', r#"\""#);
            let local_escaped = local_str.replace('"', r#"\""#);
            let batch = format!("get \"{remote_escaped}\" \"{local_escaped}\"\n");
            run_sftp_batch(url, &batch)?;
        }
    }
    tmp_path.persist_noclobber(dest_file).map_err(|e| e.error)?;
    Ok(())
}

/// Uploads a local file to a remote FTP, FTPS, SFTP, or WebDAV destination.
pub fn upload_remote_file(local_file: &Path, dest_url: &RemoteUrl) -> CoreResult<()> {
    validate_remote_url(dest_url)?;
    match dest_url.protocol {
        RemoteProtocol::Ftp
        | RemoteProtocol::Ftps
        | RemoteProtocol::WebDav
        | RemoteProtocol::WebDavs => {
            let mut cmd = curl_command();
            cmd.arg("-fsS")
                .arg("--connect-timeout")
                .arg("15")
                .arg("--proto")
                .arg("=ftp,ftps,http,https")
                .arg("-T")
                .arg(local_file)
                .arg("--")
                .arg(dest_url.curl_target_url(false));
            run_curl_with_auth(cmd, dest_url, "remote upload")?;
            Ok(())
        }
        RemoteProtocol::Sftp => {
            let local_str = local_file.to_string_lossy();
            reject_control_chars(&local_str, "local upload path")?;
            let local_escaped = local_str.replace('"', r#"\""#);
            let remote_escaped = dest_url.remote_path.replace('"', r#"\""#);
            let batch = format!("put \"{local_escaped}\" \"{remote_escaped}\"\n");
            run_sftp_batch(dest_url, &batch)?;
            Ok(())
        }
    }
}

fn list_ftp_via_curl(url: &RemoteUrl) -> CoreResult<Vec<RemoteEntry>> {
    validate_remote_url(url)?;
    let mut cmd = curl_command();
    cmd.arg("-fsS")
        .arg("--connect-timeout")
        .arg("15")
        .arg("--max-time")
        .arg("30")
        .arg("--proto")
        .arg("=ftp,ftps")
        .arg("--")
        .arg(url.curl_target_url(true));
    let stdout = run_curl_with_auth(cmd, url, "FTP listing")?;
    Ok(parse_ftp_list(&stdout))
}

fn list_webdav_via_curl(url: &RemoteUrl) -> CoreResult<Vec<RemoteEntry>> {
    validate_remote_url(url)?;
    let mut cmd = curl_command();
    cmd.arg("-fsS")
        .arg("--connect-timeout")
        .arg("15")
        .arg("--max-time")
        .arg("30")
        .arg("--proto")
        .arg("=http,https")
        .arg("-X")
        .arg("PROPFIND")
        .arg("-H")
        .arg("Depth: 1")
        .arg("-w")
        .arg("\\n%{http_code} %{redirect_url}")
        .arg("--")
        .arg(url.curl_target_url(true));
    let stdout = run_curl_with_auth(cmd, url, "WebDAV listing")?;
    let body = read_multistatus(&stdout)?;
    Ok(parse_webdav_propfind_xml(body, &url.remote_path))
}

fn read_multistatus(response: &str) -> io::Result<&str> {
    let (body, trailer) = response.rsplit_once('\n').unwrap_or(("", response));
    let (status, redirect) = trailer.split_once(' ').unwrap_or((trailer, ""));
    match (status, redirect.trim()) {
        ("207", _) => Ok(body),
        (_, "") => Err(io::Error::other(format!(
            "The server did not return a WebDAV folder (HTTP status {status})"
        ))),
        (_, target) => Err(io::Error::other(format!(
            "The server moved this folder. Connect to {target} instead"
        ))),
    }
}

fn list_sftp_via_openssh(url: &RemoteUrl) -> CoreResult<Vec<RemoteEntry>> {
    validate_remote_url(url)?;
    let escaped = url.remote_path.replace('"', r#"\""#);
    let batch = format!("ls -la \"{escaped}\"\n");
    let stdout = run_sftp_batch(url, &batch)?;
    Ok(parse_ftp_list(&stdout))
}

fn run_sftp_batch(url: &RemoteUrl, batch_cmds: &str) -> CoreResult<String> {
    if url.password.as_deref().is_some_and(|p| !p.is_empty()) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "SFTP uses Windows OpenSSH key authentication (~/.ssh/id_ed25519 or ssh-agent); leave Password empty for SFTP.",
        )
        .into());
    }
    let sys_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let sftp_exe = sys_root.join("System32").join("OpenSSH").join("sftp.exe");
    let exe = if sftp_exe.is_file() {
        sftp_exe
    } else {
        PathBuf::from("sftp.exe")
    };
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW_FLAG);
    cmd.arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("ConnectTimeout=15")
        .arg("-b")
        .arg("-");
    if let Some(p) = url.port {
        cmd.arg("-P").arg(p.to_string());
    }
    let target = match &url.username {
        Some(u) if !u.is_empty() => format!("{u}@{}", url.host),
        _ => url.host.clone(),
    };
    cmd.arg("--")
        .arg(target)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(batch_cmds.as_bytes());
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::other(if stderr.is_empty() {
            format!(
                "SFTP failed (status {}). Ensure SSH key auth is configured.",
                out.status
            )
        } else {
            stderr
        })
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn curl_command() -> Command {
    let sys_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let native = sys_root.join("System32").join("curl.exe");
    let mut cmd = Command::new(if native.is_file() {
        native
    } else {
        PathBuf::from("curl.exe")
    });
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW_FLAG);
    // Ignore user _curlrc for deterministic behavior across machines.
    cmd.arg("--disable");
    cmd
}

fn push_formatted_host(out: &mut String, host: &str) {
    if host.contains(':') && !host.starts_with('[') {
        out.push('[');
        out.push_str(host);
        out.push(']');
    } else {
        out.push_str(host);
    }
}

fn reject_control_chars(value: &str, label: &str) -> io::Result<()> {
    if value.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0')) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid control characters in {label}"),
        ));
    }
    Ok(())
}

fn validate_remote_url(url: &RemoteUrl) -> io::Result<()> {
    if url.host.is_empty() || url.host.starts_with('-') || url.host.chars().any(char::is_whitespace)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid remote hostname",
        ));
    }
    reject_control_chars(&url.host, "remote hostname")?;
    reject_control_chars(&url.remote_path, "remote path")?;
    if let Some(u) = &url.username {
        reject_control_chars(u, "username")?;
        if u.starts_with('-') && url.protocol == RemoteProtocol::Sftp {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid SFTP username",
            ));
        }
    }
    if let Some(p) = &url.password {
        reject_control_chars(p, "password")?;
    }
    Ok(())
}

fn unescape_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Passes curl credentials via `-K -` stdin so passwords never appear on the process command line.
fn run_curl_with_auth(mut cmd: Command, url: &RemoteUrl, op_name: &str) -> CoreResult<String> {
    let config_stdin = url.username.as_deref().filter(|u| !u.is_empty()).map(|u| {
        let raw = format!("{u}:{}", url.password.as_deref().unwrap_or_default());
        let escaped = raw.replace('\\', r"\\").replace('"', r#"\""#);
        format!("user = \"{escaped}\"\n")
    });

    if let Some(cfg) = config_stdin {
        cmd.arg("-K")
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(cfg.as_bytes());
        }
        let out = child.wait_with_output()?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(io::Error::other(if stderr.is_empty() {
                format!("{op_name} failed with status {}", out.status)
            } else {
                stderr
            })
            .into());
        }
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }

    let out = cmd.output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::other(if stderr.is_empty() {
            format!("{op_name} failed with status {}", out.status)
        } else {
            stderr
        })
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn find_tag_start(haystack_lower: &str, tag: &str) -> Option<usize> {
    let mut idx = 0usize;
    while let Some(lt) = haystack_lower[idx..].find('<') {
        let abs = idx + lt;
        let after = &haystack_lower[abs + 1..];
        if !after.starts_with('/') {
            let name_end = after
                .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
                .unwrap_or(after.len());
            let qname = &after[..name_end];
            let local = qname.rsplit(':').next().unwrap_or(qname);
            if local == tag {
                return Some(abs);
            }
        }
        idx = abs + 1;
    }
    None
}

fn find_tag_end(haystack_lower: &str, tag: &str) -> Option<usize> {
    let mut idx = 0usize;
    while let Some(lt) = haystack_lower[idx..].find("</") {
        let abs = idx + lt;
        let after = &haystack_lower[abs + 2..];
        if let Some(gt) = after.find('>') {
            let qname = after[..gt].trim();
            let local = qname.rsplit(':').next().unwrap_or(qname);
            if local == tag {
                return Some(abs + 2 + gt + 1);
            }
        }
        idx = abs + 2;
    }
    None
}

fn extract_tag_text(block: &str, block_lower: &str, tag: &str) -> Option<String> {
    let start = find_tag_start(block_lower, tag)?;
    let open_end = block_lower[start..].find('>')? + start + 1;
    let end_rel = find_tag_end(&block_lower[open_end..], tag)?;
    let close_lt = block_lower[open_end..open_end + end_rel].rfind("</")?;
    Some(block[open_end..open_end + close_lt].trim().to_string())
}

fn strip_url_origin(href: &str) -> &str {
    if let Some(after_scheme) = href.split_once("://").map(|(_, r)| r) {
        if let Some(slash) = after_scheme.find('/') {
            return &after_scheme[slash..];
        }
    }
    href
}

fn normalize_dav_path(p: &str) -> String {
    let trimmed = p.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_encode_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webdav_listing_requires_a_multistatus_response() {
        assert_eq!(read_multistatus("<xml/>\n207 ").unwrap(), "<xml/>");
        assert!(read_multistatus("<html/>\n200 ").is_err());
        let moved = read_multistatus("\n301 https://example.org/dav/").unwrap_err();
        assert!(moved.to_string().contains("https://example.org/dav/"));
    }
}
