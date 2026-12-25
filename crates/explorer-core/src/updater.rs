//! GitHub Releases auto-update checker and installer downloader.
//!
//! Uses Windows' built-in `System32\curl.exe` (Schannel TLS) so zero external SSL/HTTP crates
//! are needed and the binary stays compact.

use sha2::{Digest, Sha256};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::NamedTempFile;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use serde::Deserialize;

use crate::{CoreError, CoreResult};

#[cfg(windows)]
const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;

/// Default GitHub `owner/repo` slug queried for releases (overridable via `OXIPLORER_UPDATE_REPO`).
pub const DEFAULT_GITHUB_REPO: &str = "beyondsighttech/oxiplorer";

/// Version precedence follows SemVer, ignoring build metadata.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    prerelease: semver::Prerelease,
}

impl SemVer {
    /// Accept legacy two-part version numbers as well as ordinary release tags.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let text = raw.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let version = if text.bytes().filter(|&b| b == b'.').count() == 1
            && text.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        {
            semver::Version::parse(&format!("{text}.0"))
        } else {
            semver::Version::parse(text)
        }
        .ok()?;
        Some(Self {
            major: version.major,
            minor: version.minor,
            patch: version.patch,
            prerelease: version.pre,
        })
    }
}

const MAX_SETUP_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct InstallerCheck {
    size: u64,
    sha256: String,
}

/// Metadata extracted from a GitHub Release payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// Raw git tag (e.g. `"v0.2.0"`).
    pub tag_name: String,
    /// Normalized version string (e.g. `"0.2.0"`).
    pub version: String,
    /// Human-readable release notes URL.
    pub html_url: String,
    /// Direct download URL for the Windows installer asset (`.exe`), if attached.
    pub installer_url: Option<String>,
    /// Asset filename (e.g. `"OxiPlorer-Setup-0.2.0.exe"`), if attached.
    pub installer_name: Option<String>,
    /// Release notes body (truncated for UI display).
    pub notes: String,
    check: Option<InstallerCheck>,
}

/// Result of comparing the current version against the latest GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    /// Already running the latest (or newer) version.
    UpToDate { current: String },
    /// A newer release is available on GitHub.
    UpdateAvailable(ReleaseInfo),
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
    size: Option<u64>,
}

fn valid_repo(repo: &str) -> bool {
    let valid = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    repo.split_once('/')
        .is_some_and(|(owner, name)| valid(owner) && valid(name))
}

/// Resolves the GitHub `owner/repo` slug (`OXIPLORER_UPDATE_REPO` env var or [`DEFAULT_GITHUB_REPO`]).
#[must_use]
pub fn resolve_update_repo() -> String {
    std::env::var("OXIPLORER_UPDATE_REPO")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| valid_repo(s))
        .unwrap_or_else(|| DEFAULT_GITHUB_REPO.to_string())
}

/// Parses a GitHub `/releases/latest` JSON body into [`ReleaseInfo`].
pub fn parse_github_release_json(json: &str) -> CoreResult<ReleaseInfo> {
    parse_release(json, DEFAULT_GITHUB_REPO)
}

fn parse_release(json: &str, repo: &str) -> CoreResult<ReleaseInfo> {
    let parsed: GhRelease = serde_json::from_str(json)
        .map_err(|e| CoreError::Io(io::Error::new(io::ErrorKind::InvalidData, e)))?;
    let ver = SemVer::parse(&parsed.tag_name).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "Invalid GitHub release version")
    })?;
    let version = format!("{}.{}.{}", ver.major, ver.minor, ver.patch);
    let tag = parsed.tag_name;
    if parsed.draft
        || parsed.prerelease
        || !ver.prerelease.is_empty()
        || !(tag == version || tag == format!("v{version}"))
    {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "Expected a stable version tag").into(),
        );
    }
    let html_url = format!("https://github.com/{repo}/releases/tag/{tag}");
    let name = format!("OxiPlorer-Setup-{version}.exe");
    let url = format!("https://github.com/{repo}/releases/download/{tag}/{name}");
    // Forks may check for releases, but only the project's own Windows installer
    // can be offered for download and launch from the application.
    let check = parsed
        .assets
        .iter()
        .find(|a| repo == DEFAULT_GITHUB_REPO && a.name == name && a.browser_download_url == url)
        .and_then(|a| {
            let size = a.size.filter(|n| (1..=MAX_SETUP_BYTES).contains(n))?;
            let digest = a.digest.as_deref()?.strip_prefix("sha256:")?;
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            Some(InstallerCheck {
                size,
                sha256: digest.to_ascii_lowercase(),
            })
        });
    let notes = parsed
        .body
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|c| *c != '\0')
        .take(500)
        .collect();
    Ok(ReleaseInfo {
        tag_name: tag,
        version,
        html_url,
        installer_url: check.as_ref().map(|_| url),
        installer_name: check.as_ref().map(|_| name),
        notes,
        check,
    })
}

/// Compares `current_version` against `latest` and returns [`UpdateStatus`].
#[must_use]
pub fn compare_release_version(current_version: &str, latest: ReleaseInfo) -> UpdateStatus {
    let cur = SemVer::parse(current_version);
    let next = SemVer::parse(&latest.tag_name).or_else(|| SemVer::parse(&latest.version));
    match (cur, next) {
        (Some(c), Some(n)) if n > c => UpdateStatus::UpdateAvailable(latest),
        _ => UpdateStatus::UpToDate {
            current: current_version.to_string(),
        },
    }
}

/// Queries GitHub Releases (`https://api.github.com/repos/{repo}/releases/latest`) for updates.
pub fn check_github_update(repo: &str, current_version: &str) -> CoreResult<UpdateStatus> {
    if !valid_repo(repo) || SemVer::parse(current_version).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid repository or current version",
        )
        .into());
    }
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut cmd = native_curl_command();
    cmd.args(["--max-filesize", "4194304"])
        .arg("--connect-timeout")
        .arg("10")
        .arg("--max-time")
        .arg("20")
        .arg("-H")
        .arg("Accept: application/vnd.github+json")
        .arg("-H")
        .arg(format!("User-Agent: OxiPlorer/{current_version}"))
        .arg(&api_url);

    let out = cmd.output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::other(if stderr.is_empty() {
            format!("GitHub update check failed ({})", out.status)
        } else {
            stderr
        })
        .into());
    }
    let body = String::from_utf8_lossy(&out.stdout);
    let info = parse_release(&body, repo)?;
    Ok(compare_release_version(current_version, info))
}

fn verify_installer(path: &Path, expected: &InstallerCheck) -> io::Result<()> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() != expected.size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Installer size does not match the GitHub release",
        ));
    }
    let mut sha = Sha256::new();
    io::copy(&mut file, &mut sha)?;
    if format!("{:x}", sha.finalize()) != expected.sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Installer SHA-256 does not match the GitHub release",
        ));
    }
    Ok(())
}

/// Only publish a complete Windows installer matching the official GitHub release digest.
pub fn download_update_installer(info: &ReleaseInfo, dest_dir: &Path) -> CoreResult<PathBuf> {
    let check = info.check.as_ref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "No verifiable installer in this release",
        )
    })?;
    let version = semver::Version::parse(&info.version)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let name = format!("OxiPlorer-Setup-{version}.exe");
    let tag = &info.tag_name;
    let url = format!("https://github.com/{DEFAULT_GITHUB_REPO}/releases/download/{tag}/{name}");
    if !version.pre.is_empty()
        || !version.build.is_empty()
        || !(tag == &info.version || *tag == format!("v{version}"))
        || info.installer_name.as_ref() != Some(&name)
        || info.installer_url.as_ref() != Some(&url)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unexpected installer URL or filename",
        )
        .into());
    }
    std::fs::create_dir_all(dest_dir)?;
    let dest_path = dest_dir.join(name);
    if dest_path.try_exists()? {
        verify_installer(&dest_path, check)?;
        return Ok(dest_path);
    }
    let partial = NamedTempFile::new_in(dest_dir)?;
    let out = native_curl_command()
        .args([
            "--connect-timeout",
            "15",
            "--max-time",
            "300",
            "--max-filesize",
        ])
        .arg(check.size.to_string())
        .arg("-H")
        .arg(format!("User-Agent: OxiPlorer/{}", crate::version()))
        .stdout(partial.reopen()?)
        .arg(url)
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "Installer download failed ({}). {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
        .into());
    }
    verify_installer(partial.path(), check)?;
    partial
        .persist_noclobber(&dest_path)
        .map_err(|err| err.error)?;
    Ok(dest_path)
}

fn native_curl_command() -> Command {
    let sys_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let mut cmd = Command::new(sys_root.join("System32").join("curl.exe"));
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW_FLAG);
    // Disable user curl configuration for repeatable downloads on every computer.
    cmd.args([
        "--disable",
        "-fsSL",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "5",
    ]);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_semver_parse_and_compare() {
        let v010 = SemVer::parse("0.1.0").unwrap();
        let v010_tag = SemVer::parse("v0.1.0").unwrap();
        let v01 = SemVer::parse("v0.1").unwrap();
        let v020 = SemVer::parse("v0.2.0").unwrap();
        let v020_beta = SemVer::parse("v0.2.0-beta.1").unwrap();
        let v100 = SemVer::parse("1.0.0").unwrap();

        assert_eq!(v010, v010_tag);
        assert_eq!(v010, v01);
        assert!(v020_beta > v010);
        assert!(v020 > v020_beta);
        assert!(v100 > v020);
        assert!(SemVer::parse("not-a-version").is_none());
        assert!(SemVer::parse("v1.2.3.4").is_none());
        assert!(SemVer::parse("v1.02.3").is_none());
        assert!(SemVer::parse("1.0.0-beta.2") < SemVer::parse("1.0.0-beta.11"));
        assert_eq!(SemVer::parse("1.0.0+build-x"), Some(v100));
    }

    #[test]
    fn test_parse_github_release_json_and_compare() {
        let payload = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/beyondsighttech/oxiplorer/releases/tag/v0.2.0",
            "body": "Faster search and new themes.",
            "assets": [
                {"name": "oxiplorer-0.2.0-portable.zip", "browser_download_url": "https://github.com/beyondsighttech/oxiplorer/releases/download/v0.2.0/oxiplorer-0.2.0-portable.zip"},
                {"name": "OxiPlorer-Setup-0.2.0.exe", "size": 3,
                 "digest": "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                 "browser_download_url": "https://github.com/beyondsighttech/oxiplorer/releases/download/v0.2.0/OxiPlorer-Setup-0.2.0.exe"}
            ]
        }"#;

        let info = parse_github_release_json(payload).expect("parse release");
        assert_eq!(info.version, "0.2.0");
        let tmp = tempfile::tempdir().unwrap();
        let cached = tmp.path().join("OxiPlorer-Setup-0.2.0.exe");
        for bytes in [b"ab".as_slice(), b"abd"] {
            std::fs::write(&cached, bytes).unwrap();
            assert!(download_update_installer(&info, tmp.path()).is_err());
            assert_eq!(std::fs::read(&cached).unwrap(), bytes);
        }
        std::fs::write(&cached, b"abc").unwrap();
        assert_eq!(
            download_update_installer(&info, tmp.path()).unwrap(),
            cached
        );
        let mut unexpected = info.clone();
        unexpected.installer_url = Some("https://example.org/setup.exe".into());
        assert!(download_update_installer(&unexpected, tmp.path()).is_err());
        assert_eq!(
            info.installer_name.as_deref(),
            Some("OxiPlorer-Setup-0.2.0.exe")
        );
        assert!(info
            .installer_url
            .as_deref()
            .is_some_and(|u| u.ends_with("OxiPlorer-Setup-0.2.0.exe")));

        assert!(matches!(
            compare_release_version("0.1.0", info.clone()),
            UpdateStatus::UpdateAvailable(_)
        ));
        assert!(matches!(
            compare_release_version("0.2.0", info),
            UpdateStatus::UpToDate { .. }
        ));
    }

    #[test]
    fn release_metadata_handles_null_notes_and_does_not_offer_unverified_installers() {
        let no_notes = r#"{"tag_name":"v1.0.0","body":null,"assets":[]}"#;
        let info = parse_github_release_json(no_notes).unwrap();
        assert!(info.notes.is_empty());
        assert_eq!(
            info.html_url,
            "https://github.com/beyondsighttech/oxiplorer/releases/tag/v1.0.0"
        );
        for tag in ["v1.0.0-beta.2", "v1.0.0.3", "v1.0.0/extra"] {
            assert!(parse_github_release_json(&no_notes.replace("v1.0.0", tag)).is_err());
        }
        for flag in ["draft", "prerelease"] {
            assert!(parse_github_release_json(
                &no_notes.replace("\"body\"", &format!("\"{flag}\":true,\"body\""))
            )
            .is_err());
        }
        let release = r#"{"tag_name":"v1.0.0","assets":[
            {"name":"other.exe","browser_download_url":"https://github.com/beyondsighttech/oxiplorer/releases/download/v1.0.0/other.exe"},
            {"name":"OxiPlorer-Setup-1.0.0.exe","size":3,"digest":"sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad","browser_download_url":"https://github.com/beyondsighttech/oxiplorer/releases/download/v1.0.0/OxiPlorer-Setup-1.0.0.exe"}
        ]}"#;
        for invalid in [
            release.replace("https://github.com/", "https://example.org/"),
            release.replace("oxiplorer/releases", "other/releases"),
            release.replace("sha256:", "wrong:"),
            release.replace("\"size\":3", "\"size\":0"),
            release.replace("download/v1.0", "download/v1.1"),
            release.replace("Setup-1.0", "Setup-0.9"),
            release.replace("https:", "http:"),
        ] {
            let info = parse_github_release_json(&invalid).unwrap();
            assert!(info.installer_url.is_none(), "{invalid}");
        }
    }

    #[test]
    #[ignore = "requires network to the official GitHub release"]
    fn live_download_official_installer_without_running_it() {
        let UpdateStatus::UpdateAvailable(info) =
            check_github_update(DEFAULT_GITHUB_REPO, "0.0.0").unwrap()
        else {
            panic!("missing release")
        };
        let tmp = tempfile::tempdir().unwrap();
        let path = download_update_installer(&info, tmp.path()).unwrap();
        assert!(path.starts_with(tmp.path()));
        assert_eq!(
            path.file_name().unwrap().to_str(),
            info.installer_name.as_deref()
        );
        assert!(path.metadata().unwrap().len() > 100_000);
        println!(
            "Verified installer {} ({} bytes)",
            path.file_name().unwrap().to_string_lossy(),
            path.metadata().unwrap().len()
        );
    }
}
