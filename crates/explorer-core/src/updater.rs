//! GitHub Releases auto-update checker and installer downloader.
//!
//! Uses Windows' built-in `System32\curl.exe` (Schannel TLS) so zero external SSL/HTTP crates
//! are needed and the binary stays compact.

use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use serde::Deserialize;

use crate::{CoreError, CoreResult};

#[cfg(windows)]
const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;

/// Default GitHub `owner/repo` slug queried for releases (overridable via `OXIPLORER_UPDATE_REPO`).
pub const DEFAULT_GITHUB_REPO: &str = "beyondsighttech/oxiplorer";

/// Parsed semantic version (`major.minor.patch` + optional pre-release flag).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub is_prerelease: bool,
}

impl SemVer {
    /// Parses version strings such as `"0.1.0"`, `"v0.2.1"`, `"0.1"`, or `"1.0.0-beta.1"`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        if trimmed.is_empty() {
            return None;
        }
        let (core, is_prerelease) = match trimmed.split_once(['-', '+']) {
            Some((left, _)) => (left, trimmed.contains('-')),
            None => (trimmed, false),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next().map_or(Ok(0), str::parse::<u64>).ok()?;
        let patch = parts.next().map_or(Ok(0), str::parse::<u64>).ok()?;
        Some(Self {
            major,
            minor,
            patch,
            is_prerelease,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            // A stable release (`is_prerelease == false`) is newer than a pre-release of the same number.
            .then_with(|| other.is_prerelease.cmp(&self.is_prerelease))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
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
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Resolves the GitHub `owner/repo` slug (`OXIPLORER_UPDATE_REPO` env var or [`DEFAULT_GITHUB_REPO`]).
#[must_use]
pub fn resolve_update_repo() -> String {
    std::env::var("OXIPLORER_UPDATE_REPO")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.contains('/'))
        .unwrap_or_else(|| DEFAULT_GITHUB_REPO.to_string())
}

/// Parses a GitHub `/releases/latest` JSON body into [`ReleaseInfo`].
pub fn parse_github_release_json(json: &str) -> CoreResult<ReleaseInfo> {
    let parsed: GhRelease = serde_json::from_str(json)
        .map_err(|e| CoreError::Io(io::Error::new(io::ErrorKind::InvalidData, e)))?;
    let ver = SemVer::parse(&parsed.tag_name).ok_or_else(|| {
        CoreError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unrecognized release tag: {}", parsed.tag_name),
        ))
    })?;
    let normalized = format!("{}.{}.{}", ver.major, ver.minor, ver.patch);

    // Prefer Inno Setup `.exe` installer, then any `.exe`, then `.msi`.
    let preferred = parsed
        .assets
        .iter()
        .find(|a| {
            let l = a.name.to_ascii_lowercase();
            l.ends_with(".exe") && l.contains("setup")
        })
        .or_else(|| {
            parsed
                .assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
        })
        .or_else(|| {
            parsed
                .assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".msi"))
        });

    let notes = parsed.body.trim().chars().take(500).collect::<String>();

    Ok(ReleaseInfo {
        tag_name: parsed.tag_name,
        version: normalized,
        html_url: parsed.html_url,
        installer_url: preferred.map(|a| a.browser_download_url.clone()),
        installer_name: preferred.map(|a| a.name.clone()),
        notes,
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
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut cmd = native_curl_command();
    cmd.arg("-fsSL")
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
    let info = parse_github_release_json(&body)?;
    Ok(compare_release_version(current_version, info))
}

/// Downloads the release installer asset into `dest_dir` and returns the local file path.
pub fn download_update_installer(info: &ReleaseInfo, dest_dir: &Path) -> CoreResult<PathBuf> {
    let url = info.installer_url.as_deref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "release has no Windows installer asset attached",
        )
    })?;
    if !url.starts_with("https://") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to download update over non-HTTPS URL",
        )
        .into());
    }
    std::fs::create_dir_all(dest_dir)?;
    let raw_name = info
        .installer_name
        .as_deref()
        .unwrap_or("OxiPlorer-Setup.exe");
    let safe_name: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dest_path = dest_dir.join(safe_name);

    let mut cmd = native_curl_command();
    cmd.arg("-fsSL")
        .arg("--connect-timeout")
        .arg("15")
        .arg("--max-time")
        .arg("300")
        .arg("-H")
        .arg(format!("User-Agent: OxiPlorer/{}", crate::version()))
        .arg("-o")
        .arg(&dest_path)
        .arg(url);

    let out = cmd.output()?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&dest_path);
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::other(if stderr.is_empty() {
            format!("Installer download failed ({})", out.status)
        } else {
            stderr
        })
        .into());
    }
    Ok(dest_path)
}

fn native_curl_command() -> Command {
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
    }

    #[test]
    fn test_parse_github_release_json_and_compare() {
        let payload = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/beyondsighttech/oxiplorer/releases/tag/v0.2.0",
            "body": "Faster search and new themes.",
            "assets": [
                {"name": "oxiplorer-0.2.0-portable.zip", "browser_download_url": "https://github.com/beyondsighttech/oxiplorer/releases/download/v0.2.0/oxiplorer-0.2.0-portable.zip"},
                {"name": "OxiPlorer-Setup-0.2.0.exe", "browser_download_url": "https://github.com/beyondsighttech/oxiplorer/releases/download/v0.2.0/OxiPlorer-Setup-0.2.0.exe"}
            ]
        }"#;

        let info = parse_github_release_json(payload).expect("parse release");
        assert_eq!(info.version, "0.2.0");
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
}
