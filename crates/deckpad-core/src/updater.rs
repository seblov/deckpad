//! GitHub Releases self-updater for DeckPad.
//!
//! Queries the GitHub Releases API for the repository, compares semantic versions,
//! matches the right installer asset for the current OS / packaging format
//! (Windows `.exe`, Linux `.deb` / `.rpm` / `.AppImage`, macOS Apple Silicon `.dmg`),
//! optionally verifies SHA-256 against `SHA256SUMS.txt`, and downloads/launches the update.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use thiserror::Error;

/// Default GitHub repository owner for DeckPad releases.
pub const GITHUB_OWNER: &str = "seblov";
/// Default GitHub repository name for DeckPad releases.
pub const GITHUB_REPO: &str = "deckpad";
/// Release page URL shown as a fallback or browser link.
pub const RELEASES_PAGE_URL: &str = "https://github.com/seblov/deckpad/releases";
/// Compiled DeckPad version from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Errors produced while checking for, downloading, or applying a release update.
#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("no releases have been published yet on GitHub ({0})")]
    NoReleasesPublished(String),
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("invalid version string '{0}'")]
    InvalidVersion(String),
    #[error("no installer asset found in release {tag} for {platform}")]
    NoMatchingAsset { tag: String, platform: String },
    #[error("SHA-256 checksum mismatch for {file}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to apply update: {0}")]
    Apply(String),
}

/// Semantic version (`major.minor.patch` with optional `-prerelease`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    /// Parse a version tag such as `v0.2.0`, `0.2.0`, or `v0.2.0-beta.1`.
    pub fn parse(raw: &str) -> Result<Self, UpdateError> {
        let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
        // Strip optional build metadata (`+...`)
        let without_build = trimmed.split('+').next().unwrap_or(trimmed);
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            _ => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| UpdateError::InvalidVersion(raw.to_string()))?;
        let minor = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| UpdateError::InvalidVersion(raw.to_string()))?;
        let patch = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        if parts.next().is_some() {
            return Err(UpdateError::InvalidVersion(raw.to_string()));
        }
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                // A stable release is newer than a prerelease of the same version.
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Detected platform and packaging format for choosing the right release asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallKind {
    WindowsSetupExe,
    LinuxDeb,
    LinuxRpm,
    LinuxAppImage,
    MacOsArm64Dmg,
    Unknown,
}

impl InstallKind {
    /// Human-readable label for display in the GUI and CLI.
    pub fn label(self) -> &'static str {
        match self {
            Self::WindowsSetupExe => "Windows Installer (.exe)",
            Self::LinuxDeb => "Linux Debian/Ubuntu (.deb)",
            Self::LinuxRpm => "Linux Fedora/RHEL (.rpm)",
            Self::LinuxAppImage => "Linux AppImage (.AppImage)",
            Self::MacOsArm64Dmg => "macOS Apple Silicon (.dmg)",
            Self::Unknown => "Unknown platform",
        }
    }

    /// Detect the current platform and Linux package format.
    pub fn detect() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::WindowsSetupExe
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            Self::MacOsArm64Dmg
        }
        #[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
        {
            Self::Unknown
        }
        #[cfg(target_os = "linux")]
        {
            if std::env::var_os("APPIMAGE").is_some() {
                return Self::LinuxAppImage;
            }
            // Prefer the package manager that owns the installed `deckpad` package.
            if Command::new("dpkg")
                .args(["-s", "deckpad"])
                .output()
                .is_ok_and(|o| o.status.success())
            {
                return Self::LinuxDeb;
            }
            if Command::new("rpm")
                .args(["-q", "deckpad"])
                .output()
                .is_ok_and(|o| o.status.success())
            {
                return Self::LinuxRpm;
            }
            // Fallback: check which package manager exists on the system.
            if Path::new("/usr/bin/dpkg").exists() {
                Self::LinuxDeb
            } else if Path::new("/usr/bin/rpm").exists() {
                Self::LinuxRpm
            } else {
                Self::LinuxAppImage
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            Self::Unknown
        }
    }
}

/// One downloadable file attached to a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
}

/// Parsed metadata for the latest GitHub release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: SemVer,
    pub name: String,
    pub body: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub assets: Vec<ReleaseAsset>,
    pub matched_asset: Option<ReleaseAsset>,
    pub checksums_asset: Option<ReleaseAsset>,
}

/// Result of checking GitHub Releases against the currently running version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateCheckResult {
    UpToDate {
        current: SemVer,
        latest: SemVer,
        release_url: String,
    },
    UpdateAvailable {
        current: SemVer,
        release: ReleaseInfo,
    },
}

/// Outcome of applying (or launching) a downloaded update package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    pub downloaded_path: PathBuf,
    pub checksum_verified: bool,
    pub message: String,
    pub should_exit_app: bool,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseResponse {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAssetResponse>,
}

#[derive(Debug, Deserialize)]
struct GithubAssetResponse {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .user_agent(format!("deckpad/{CURRENT_VERSION}"))
        .build();
    ureq::Agent::new_with_config(config)
}

fn download_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(300)))
        .user_agent(format!("deckpad/{CURRENT_VERSION}"))
        .build();
    ureq::Agent::new_with_config(config)
}

/// Match the best release asset for `kind` from a list of GitHub release assets.
pub fn select_asset_for_kind(
    assets: &[ReleaseAsset],
    kind: InstallKind,
) -> Option<ReleaseAsset> {
    let matches = |asset: &ReleaseAsset, pred: fn(&str) -> bool| pred(&asset.name.to_ascii_lowercase());
    match kind {
        InstallKind::WindowsSetupExe => assets
            .iter()
            .find(|a| matches(a, |n| n.ends_with(".exe") && n.contains("win")))
            .or_else(|| assets.iter().find(|a| matches(a, |n| n.ends_with(".exe"))))
            .or_else(|| assets.iter().find(|a| matches(a, |n| n.ends_with(".msi"))))
            .cloned(),
        InstallKind::LinuxDeb => assets
            .iter()
            .find(|a| matches(a, |n| n.ends_with(".deb")))
            .cloned(),
        InstallKind::LinuxRpm => assets
            .iter()
            .find(|a| matches(a, |n| n.ends_with(".rpm")))
            .cloned(),
        InstallKind::LinuxAppImage => assets
            .iter()
            .find(|a| matches(a, |n| n.ends_with(".appimage")))
            .cloned(),
        InstallKind::MacOsArm64Dmg => assets
            .iter()
            .find(|a| {
                matches(a, |n| {
                    n.ends_with(".dmg") && (n.contains("arm64") || n.contains("aarch64") || n.contains("apple-silicon"))
                })
            })
            .or_else(|| assets.iter().find(|a| matches(a, |n| n.ends_with(".dmg"))))
            .cloned(),
        InstallKind::Unknown => None,
    }
}

/// Parse a `SHA256SUMS.txt` file (`<hex>  <filename>` lines) and return the expected hash for `filename`.
pub fn parse_sha256sums(contents: &str, filename: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        let base = Path::new(name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(name);
        if base == filename && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Query GitHub Releases for the latest version and compare it with [`CURRENT_VERSION`].
pub fn check_for_updates() -> Result<UpdateCheckResult, UpdateError> {
    check_for_updates_from(GITHUB_OWNER, GITHUB_REPO, CURRENT_VERSION, InstallKind::detect())
}

/// Query a specific GitHub repository's latest release against an explicit current version and install kind.
pub fn check_for_updates_from(
    owner: &str,
    repo: &str,
    current_version: &str,
    install_kind: InstallKind,
) -> Result<UpdateCheckResult, UpdateError> {
    let current = SemVer::parse(current_version)?;
    let url = format!("https://api.github.com/repos/{owner}/{repo}/releases/latest");
    let response = http_agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call();

    let mut response = match response {
        Ok(resp) => resp,
        Err(ureq::Error::StatusCode(404)) => {
            return Err(UpdateError::NoReleasesPublished(format!(
                "https://github.com/{owner}/{repo}/releases"
            )));
        }
        Err(err) => return Err(UpdateError::Http(err.to_string())),
    };

    let parsed: GithubReleaseResponse = response
        .body_mut()
        .read_json()
        .map_err(|err| UpdateError::Http(err.to_string()))?;

    let latest = SemVer::parse(&parsed.tag_name)?;
    let assets: Vec<ReleaseAsset> = parsed
        .assets
        .into_iter()
        .map(|a| ReleaseAsset {
            name: a.name,
            download_url: a.browser_download_url,
            size: a.size,
        })
        .collect();

    if latest <= current {
        return Ok(UpdateCheckResult::UpToDate {
            current,
            latest,
            release_url: parsed.html_url,
        });
    }

    let matched_asset = select_asset_for_kind(&assets, install_kind);
    let checksums_asset = assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .cloned();

    let release_name = parsed
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| parsed.tag_name.clone());

    Ok(UpdateCheckResult::UpdateAvailable {
        current,
        release: ReleaseInfo {
            tag_name: parsed.tag_name,
            version: latest,
            name: release_name,
            body: parsed.body.unwrap_or_default(),
            html_url: parsed.html_url,
            published_at: parsed.published_at,
            assets,
            matched_asset,
            checksums_asset,
        },
    })
}

/// Directory where DeckPad stages downloaded update packages.
pub fn default_update_dir(tag: &str) -> PathBuf {
    let safe_tag: String = tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    std::env::temp_dir().join(format!("deckpad-update-{safe_tag}"))
}

/// Download a release asset to `dest_dir`, verifying SHA-256 if `checksums_asset` is present.
pub fn download_release_asset(
    release: &ReleaseInfo,
    install_kind: InstallKind,
    dest_dir: &Path,
) -> Result<(PathBuf, bool), UpdateError> {
    let asset = release
        .matched_asset
        .clone()
        .or_else(|| select_asset_for_kind(&release.assets, install_kind))
        .ok_or_else(|| UpdateError::NoMatchingAsset {
            tag: release.tag_name.clone(),
            platform: install_kind.label().to_string(),
        })?;

    fs::create_dir_all(dest_dir)?;
    let dest_path = dest_dir.join(&asset.name);

    let mut resp = download_agent()
        .get(&asset.download_url)
        .header("Accept", "application/octet-stream")
        .call()
        .map_err(|err| UpdateError::Http(err.to_string()))?;

    let mut reader = resp.body_mut().as_reader();
    let mut file = File::create(&dest_path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
    }
    file.flush()?;

    let actual_hex = format!("{:x}", hasher.finalize());
    let mut verified = false;
    if let Some(sums_asset) = &release.checksums_asset {
        if let Ok(mut sums_resp) = http_agent().get(&sums_asset.download_url).call() {
            if let Ok(text) = sums_resp.body_mut().read_to_string() {
                if let Some(expected_hex) = parse_sha256sums(&text, &asset.name) {
                    if expected_hex != actual_hex {
                        let _ = fs::remove_file(&dest_path);
                        return Err(UpdateError::ChecksumMismatch {
                            file: asset.name,
                            expected: expected_hex,
                            actual: actual_hex,
                        });
                    }
                    verified = true;
                }
            }
        }
    }

    Ok((dest_path, verified))
}

/// Download and launch/apply the update for the current platform.
pub fn download_and_apply_update(
    release: &ReleaseInfo,
    install_kind: InstallKind,
) -> Result<ApplyOutcome, UpdateError> {
    let dest_dir = default_update_dir(&release.tag_name);
    let (downloaded_path, checksum_verified) =
        download_release_asset(release, install_kind, &dest_dir)?;
    apply_downloaded_update(&downloaded_path, install_kind, checksum_verified)
}

/// Silent, unattended installer flags for the Windows Inno Setup updater.
pub fn windows_silent_installer_args() -> &'static [&'static str] {
    &[
        "/VERYSILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/CLOSEAPPLICATIONS",
        "/FORCECLOSEAPPLICATIONS",
        "/SP-",
    ]
}

/// Apply or launch an already-downloaded installer package.
pub fn apply_downloaded_update(
    downloaded_path: &Path,
    install_kind: InstallKind,
    checksum_verified: bool,
) -> Result<ApplyOutcome, UpdateError> {
    match install_kind {
        InstallKind::WindowsSetupExe => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                // Stop the daemon first so the installer can replace its binary.
                let _ = Command::new("taskkill")
                    .args(["/IM", "deckpad-daemon.exe", "/T", "/F"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            #[allow(unused_mut)]
            let mut installer = Command::new(downloaded_path);
            installer
                .args(windows_silent_installer_args())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                installer.creation_flags(CREATE_NO_WINDOW);
            }
            installer
                .spawn()
                .map_err(|err| UpdateError::Apply(format!("could not launch installer: {err}")))?;
            Ok(ApplyOutcome {
                downloaded_path: downloaded_path.to_path_buf(),
                checksum_verified,
                message: "Installing DeckPad update silently — DeckPad will restart automatically..."
                    .into(),
                should_exit_app: true,
            })
        }
        InstallKind::LinuxAppImage => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = fs::metadata(downloaded_path)?.permissions();
                perms.set_mode(0o755);
                fs::set_permissions(downloaded_path, perms)?;
            }
            if let Some(current_appimage) = std::env::var_os("APPIMAGE") {
                let target = PathBuf::from(current_appimage);
                let backup = target.with_extension("AppImage.old");
                let _ = fs::remove_file(&backup);
                fs::rename(&target, &backup).map_err(|err| {
                    UpdateError::Apply(format!("could not back up current AppImage: {err}"))
                })?;
                if let Err(err) = fs::copy(downloaded_path, &target) {
                    let _ = fs::rename(&backup, &target);
                    return Err(UpdateError::Apply(format!(
                        "could not replace AppImage: {err}"
                    )));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mut perms = fs::metadata(&target)?.permissions();
                    perms.set_mode(0o755);
                    let _ = fs::set_permissions(&target, perms);
                }
                let _ = fs::remove_file(&backup);
                Ok(ApplyOutcome {
                    downloaded_path: target.clone(),
                    checksum_verified,
                    message: format!(
                        "Updated AppImage at {}. Restart DeckPad to run the new version.",
                        target.display()
                    ),
                    should_exit_app: false,
                })
            } else {
                Ok(ApplyOutcome {
                    downloaded_path: downloaded_path.to_path_buf(),
                    checksum_verified,
                    message: format!(
                        "Downloaded AppImage to {}. Run it directly to use the new version.",
                        downloaded_path.display()
                    ),
                    should_exit_app: false,
                })
            }
        }
        InstallKind::LinuxDeb => {
            let launched = Command::new("xdg-open").arg(downloaded_path).spawn().is_ok();
            let message = if launched {
                format!(
                    "Opened {} in your software installer (or run: sudo apt install {}).",
                    downloaded_path.display(),
                    downloaded_path.display()
                )
            } else {
                format!(
                    "Downloaded {}. Install with: sudo apt install {}",
                    downloaded_path.display(),
                    downloaded_path.display()
                )
            };
            Ok(ApplyOutcome {
                downloaded_path: downloaded_path.to_path_buf(),
                checksum_verified,
                message,
                should_exit_app: false,
            })
        }
        InstallKind::LinuxRpm => {
            let launched = Command::new("xdg-open").arg(downloaded_path).spawn().is_ok();
            let message = if launched {
                format!(
                    "Opened {} in your software installer (or run: sudo dnf install {}).",
                    downloaded_path.display(),
                    downloaded_path.display()
                )
            } else {
                format!(
                    "Downloaded {}. Install with: sudo dnf install {}",
                    downloaded_path.display(),
                    downloaded_path.display()
                )
            };
            Ok(ApplyOutcome {
                downloaded_path: downloaded_path.to_path_buf(),
                checksum_verified,
                message,
                should_exit_app: false,
            })
        }
        InstallKind::MacOsArm64Dmg => {
            Command::new("open")
                .arg(downloaded_path)
                .spawn()
                .map_err(|err| UpdateError::Apply(format!("could not open .dmg: {err}")))?;
            Ok(ApplyOutcome {
                downloaded_path: downloaded_path.to_path_buf(),
                checksum_verified,
                message: format!(
                    "Mounted {}. Drag DeckPad.app into Applications to complete the update.",
                    downloaded_path.display()
                ),
                should_exit_app: false,
            })
        }
        InstallKind::Unknown => Ok(ApplyOutcome {
            downloaded_path: downloaded_path.to_path_buf(),
            checksum_verified,
            message: format!("Downloaded update to {}.", downloaded_path.display()),
            should_exit_app: false,
        }),
    }
}

/// Format a byte count into a compact human-readable string (e.g. `9.3 MB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_compares_semver_tags() {
        let v010 = SemVer::parse("0.1.0").unwrap();
        let v020_tag = SemVer::parse("v0.2.0").unwrap();
        let v020_beta = SemVer::parse("v0.2.0-beta.1").unwrap();
        let v100 = SemVer::parse("v1.0.0+build.5").unwrap();

        assert!(v010 < v020_beta);
        assert!(v020_beta < v020_tag);
        assert!(v020_tag < v100);
        assert_eq!(v020_tag.to_string(), "0.2.0");
        assert_eq!(v020_beta.to_string(), "0.2.0-beta.1");
        assert!(SemVer::parse("not-a-version").is_err());
    }

    #[test]
    fn selects_expected_asset_per_platform() {
        let assets = vec![
            ReleaseAsset {
                name: "deckpad-0.2.0-windows-x64-setup.exe".into(),
                download_url: "https://example.invalid/win.exe".into(),
                size: 10_000_000,
            },
            ReleaseAsset {
                name: "deckpad-0.2.0-linux-amd64.deb".into(),
                download_url: "https://example.invalid/linux.deb".into(),
                size: 9_000_000,
            },
            ReleaseAsset {
                name: "deckpad-0.2.0-linux-x86_64.rpm".into(),
                download_url: "https://example.invalid/linux.rpm".into(),
                size: 9_100_000,
            },
            ReleaseAsset {
                name: "deckpad-0.2.0-linux-x86_64.AppImage".into(),
                download_url: "https://example.invalid/linux.AppImage".into(),
                size: 12_000_000,
            },
            ReleaseAsset {
                name: "deckpad-0.2.0-macos-arm64.dmg".into(),
                download_url: "https://example.invalid/macos.dmg".into(),
                size: 11_000_000,
            },
        ];

        assert_eq!(
            select_asset_for_kind(&assets, InstallKind::WindowsSetupExe)
                .unwrap()
                .name,
            "deckpad-0.2.0-windows-x64-setup.exe"
        );
        assert_eq!(
            select_asset_for_kind(&assets, InstallKind::LinuxDeb)
                .unwrap()
                .name,
            "deckpad-0.2.0-linux-amd64.deb"
        );
        assert_eq!(
            select_asset_for_kind(&assets, InstallKind::LinuxRpm)
                .unwrap()
                .name,
            "deckpad-0.2.0-linux-x86_64.rpm"
        );
        assert_eq!(
            select_asset_for_kind(&assets, InstallKind::LinuxAppImage)
                .unwrap()
                .name,
            "deckpad-0.2.0-linux-x86_64.AppImage"
        );
        assert_eq!(
            select_asset_for_kind(&assets, InstallKind::MacOsArm64Dmg)
                .unwrap()
                .name,
            "deckpad-0.2.0-macos-arm64.dmg"
        );
    }

    #[test]
    fn parses_sha256sums_correctly() {
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let text = format!(
            "# checksums\n{hash}  deckpad-0.2.0-linux-amd64.deb\n{hash} *dist/deckpad-0.2.0-macos-arm64.dmg\n"
        );
        assert_eq!(
            parse_sha256sums(&text, "deckpad-0.2.0-linux-amd64.deb").as_deref(),
            Some(hash)
        );
        assert_eq!(
            parse_sha256sums(&text, "deckpad-0.2.0-macos-arm64.dmg").as_deref(),
            Some(hash)
        );
        assert_eq!(parse_sha256sums(&text, "missing.deb"), None);
    }

    #[test]
    fn windows_silent_installer_args_are_unattended() {
        let args = windows_silent_installer_args();
        for expected in [
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
            "/FORCECLOSEAPPLICATIONS",
            "/SP-",
        ] {
            assert!(args.contains(&expected), "missing installer flag {expected}");
        }
    }
}
