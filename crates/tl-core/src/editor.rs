//! PhotoCraft (`storytold/photocraft`) auto-detection, custom external editor launcher with
//! shell-free CLI argument templates (`{file}`), and opt-in SHA-256 verified release download
//! (PRD §5.4, §9).
//!
//! Zero unsolicited outbound network calls: release network requests happen ONLY when the user
//! explicitly invokes `download_photocraft_release` or `fetch_latest_photocraft_release`.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use ulid::Ulid;

use crate::config::{AppConfig, AppPaths, ConfigError, EditorSettings};

/// Official PhotoCraft GitHub Releases page.
pub const PHOTOCRAFT_RELEASES_PAGE: &str = "https://github.com/storytold/photocraft/releases";
/// Official GitHub REST API endpoint for the latest PhotoCraft release.
pub const PHOTOCRAFT_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/storytold/photocraft/releases/latest";
/// Upper bound on downloaded PhotoCraft release artifact bytes (512 MiB).
pub const MAX_RELEASE_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const USER_AGENT: &str = concat!("ThumbLib/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Error)]
pub enum EditorError {
    #[error("no external editor detected or configured")]
    NoEditorFound,
    #[error("configured editor executable not found at {0}")]
    MissingExecutable(PathBuf),
    #[error("failed to launch external editor {executable}: {message}")]
    LaunchFailed {
        executable: PathBuf,
        message: String,
    },
    #[error("HTTP request failed for {url}: {message}")]
    Http { url: String, message: String },
    #[error("invalid release metadata JSON from {url}: {message}")]
    InvalidMetadata { url: String, message: String },
    #[error("release asset {asset_name} has no SHA-256 checksum; refusing unverified download")]
    MissingChecksum { asset_name: String },
    #[error("SHA-256 checksum mismatch for {asset_name}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        asset_name: String,
        expected: String,
        actual: String,
    },
    #[error("downloaded payload exceeded {MAX_RELEASE_DOWNLOAD_BYTES} byte safety limit")]
    DownloadTooLarge,
    #[error("I/O error at {path}: {message}")]
    Io { path: PathBuf, message: String },
    #[error("config persistence error: {0}")]
    Config(#[from] ConfigError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorSource {
    CustomConfigured,
    PhotoCraftConfigured,
    PhotoCraftPath,
    PhotoCraftOsInstall,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedEditor {
    pub source: EditorSource,
    pub executable: PathBuf,
    pub args_template: Vec<String>,
}

/// Detect an external editor in strict priority order (PRD §5.4):
/// 1. Configured custom editor path in `config.json`
/// 2. Configured PhotoCraft path in `config.json`
/// 3. System `PATH` lookup for `photocraft`
/// 4. Standard OS install locations
pub fn detect_editor(settings: &EditorSettings) -> Option<DetectedEditor> {
    let env_path = std::env::var_os("PATH");
    let os_candidates = default_os_photocraft_candidates();
    detect_editor_with(settings, env_path.as_deref(), &os_candidates)
}

/// Deterministic detection entry point with injectable `PATH` and OS install candidates for tests.
pub fn detect_editor_with(
    settings: &EditorSettings,
    env_path: Option<&OsStr>,
    os_candidates: &[PathBuf],
) -> Option<DetectedEditor> {
    if let Some(custom) = &settings.custom_editor_path
        && is_existing_executable(custom)
    {
        return Some(DetectedEditor {
            source: EditorSource::CustomConfigured,
            executable: custom.clone(),
            args_template: normalized_args_template(&settings.custom_editor_args),
        });
    }

    if let Some(configured) = &settings.photocraft_path
        && is_existing_executable(configured)
    {
        return Some(DetectedEditor {
            source: EditorSource::PhotoCraftConfigured,
            executable: configured.clone(),
            args_template: vec!["{file}".to_owned()],
        });
    }

    if let Some(path_var) = env_path {
        let bin_name = photocraft_binary_name();
        for dir in std::env::split_paths(path_var) {
            let candidate = dir.join(bin_name);
            if is_existing_executable(&candidate) {
                return Some(DetectedEditor {
                    source: EditorSource::PhotoCraftPath,
                    executable: candidate,
                    args_template: vec!["{file}".to_owned()],
                });
            }
        }
    }

    for candidate in os_candidates {
        if is_existing_executable(candidate) {
            return Some(DetectedEditor {
                source: EditorSource::PhotoCraftOsInstall,
                executable: candidate.clone(),
                args_template: vec!["{file}".to_owned()],
            });
        }
    }

    None
}

/// Standard OS install locations for PhotoCraft.
pub fn default_os_photocraft_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        out.push(PathBuf::from(
            "/Applications/PhotoCraft.app/Contents/MacOS/PhotoCraft",
        ));
        if let Some(home) = dirs::home_dir() {
            out.push(home.join("Applications/PhotoCraft.app/Contents/MacOS/PhotoCraft"));
        }
    } else if cfg!(target_os = "windows") {
        if let Some(local) = dirs::data_local_dir() {
            out.push(
                local
                    .join("Programs")
                    .join("PhotoCraft")
                    .join("photocraft.exe"),
            );
        }
        out.push(PathBuf::from(r"C:\Program Files\PhotoCraft\photocraft.exe"));
    } else {
        out.push(PathBuf::from("/usr/bin/photocraft"));
        out.push(PathBuf::from("/usr/local/bin/photocraft"));
        out.push(PathBuf::from(
            "/var/lib/flatpak/exports/bin/com.storytold.PhotoCraft",
        ));
        if let Some(home) = dirs::home_dir() {
            out.push(home.join(".local/bin/photocraft"));
            out.push(home.join(".local/share/flatpak/exports/bin/com.storytold.PhotoCraft"));
            out.push(home.join("Applications/PhotoCraft.AppImage"));
        }
    }
    out
}

/// Expand CLI argument templates (`{file}`) into `OsString` arguments without shell interpolation.
pub fn expand_args_template(template: &[String], file_path: &Path) -> Vec<OsString> {
    let file_str = file_path.to_string_lossy();
    let effective = normalized_args_template(template);
    effective
        .into_iter()
        .map(|arg| {
            if arg == "{file}" {
                file_path.as_os_str().to_os_string()
            } else if arg.contains("{file}") {
                OsString::from(arg.replace("{file}", &file_str))
            } else {
                OsString::from(arg)
            }
        })
        .collect()
}

/// Launch `editor` against `file_path` directly via `std::process::Command` (no shell).
pub fn launch_editor(editor: &DetectedEditor, file_path: &Path) -> Result<Child, EditorError> {
    if !editor.executable.is_file() {
        return Err(EditorError::MissingExecutable(editor.executable.clone()));
    }
    let args = expand_args_template(&editor.args_template, file_path);
    Command::new(&editor.executable)
        .args(&args)
        .spawn()
        .map_err(|e| EditorError::LaunchFailed {
            executable: editor.executable.clone(),
            message: e.to_string(),
        })
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub digest: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseFetchOutcome {
    ReleaseFound {
        tag_name: String,
        html_url: String,
        asset_count: usize,
        matched_asset: Option<String>,
    },
    NoReleasesPublished {
        http_status: u16,
        releases_url: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseDownloadOutcome {
    Installed {
        path: PathBuf,
        tag_name: String,
        sha256: String,
    },
    NoMatchingPlatformAsset {
        releases_url: String,
        tag_name: Option<String>,
        reason: String,
    },
}

/// Fetch release metadata from `endpoint_url` (explicit user action only; never unsolicited).
pub fn fetch_latest_photocraft_release(
    endpoint_url: &str,
) -> Result<ReleaseFetchOutcome, EditorError> {
    let resp = ureq::get(endpoint_url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .call();

    match resp {
        Ok(mut ok) => {
            let release: GitHubRelease =
                ok.body_mut()
                    .read_json()
                    .map_err(|e| EditorError::InvalidMetadata {
                        url: endpoint_url.to_owned(),
                        message: e.to_string(),
                    })?;
            let matched = select_platform_asset(&release.assets).map(|a| a.name.clone());
            Ok(ReleaseFetchOutcome::ReleaseFound {
                tag_name: release.tag_name,
                html_url: release
                    .html_url
                    .unwrap_or_else(|| PHOTOCRAFT_RELEASES_PAGE.to_owned()),
                asset_count: release.assets.len(),
                matched_asset: matched,
            })
        }
        Err(ureq::Error::StatusCode(404)) => Ok(ReleaseFetchOutcome::NoReleasesPublished {
            http_status: 404,
            releases_url: PHOTOCRAFT_RELEASES_PAGE.to_owned(),
        }),
        Err(err) => Err(EditorError::Http {
            url: endpoint_url.to_owned(),
            message: err.to_string(),
        }),
    }
}

/// Explicitly download the latest PhotoCraft release from `endpoint_url`, verify its SHA-256
/// checksum before placing it atomically into `install_dir`, and register `config.editor.photocraft_path`.
/// On checksum mismatch or error, deletes all temporary staged bytes and leaves `config.json` untouched.
pub fn download_photocraft_release(
    endpoint_url: &str,
    install_dir: &Path,
    paths: &AppPaths,
) -> Result<ReleaseDownloadOutcome, EditorError> {
    let resp = ureq::get(endpoint_url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .call();

    let release: GitHubRelease = match resp {
        Ok(mut ok) => ok
            .body_mut()
            .read_json()
            .map_err(|e| EditorError::InvalidMetadata {
                url: endpoint_url.to_owned(),
                message: e.to_string(),
            })?,
        Err(ureq::Error::StatusCode(404)) => {
            return Ok(ReleaseDownloadOutcome::NoMatchingPlatformAsset {
                releases_url: PHOTOCRAFT_RELEASES_PAGE.to_owned(),
                tag_name: None,
                reason: "No published PhotoCraft releases found (HTTP 404)".to_owned(),
            });
        }
        Err(err) => {
            return Err(EditorError::Http {
                url: endpoint_url.to_owned(),
                message: err.to_string(),
            });
        }
    };

    let releases_url = release
        .html_url
        .clone()
        .unwrap_or_else(|| PHOTOCRAFT_RELEASES_PAGE.to_owned());

    let Some(asset) = select_platform_asset(&release.assets) else {
        return Ok(ReleaseDownloadOutcome::NoMatchingPlatformAsset {
            releases_url,
            tag_name: Some(release.tag_name),
            reason: format!(
                "No release asset matched platform {}-{}",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        });
    };

    let expected_sha256 = resolve_expected_sha256(asset, &release.assets)?;

    fs::create_dir_all(install_dir).map_err(|e| EditorError::Io {
        path: install_dir.to_owned(),
        message: e.to_string(),
    })?;

    let part_path = install_dir.join(format!(".photocraft-download-{}.part", Ulid::new()));
    let download_res = download_and_hash_to_file(&asset.browser_download_url, &part_path);
    let actual_sha256 = match download_res {
        Ok(digest) => digest,
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }
    };

    if actual_sha256 != expected_sha256 {
        let _ = fs::remove_file(&part_path);
        return Err(EditorError::ChecksumMismatch {
            asset_name: asset.name.clone(),
            expected: expected_sha256,
            actual: actual_sha256,
        });
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&part_path, fs::Permissions::from_mode(0o755));
    }

    let final_path = install_dir.join(photocraft_binary_name());
    if let Err(err) = fs::rename(&part_path, &final_path) {
        let _ = fs::remove_file(&part_path);
        return Err(EditorError::Io {
            path: final_path,
            message: err.to_string(),
        });
    }

    let mut config = AppConfig::load_or_create(paths)?;
    config.editor.photocraft_path = Some(final_path.clone());
    config.save(paths)?;

    Ok(ReleaseDownloadOutcome::Installed {
        path: final_path,
        tag_name: release.tag_name,
        sha256: actual_sha256,
    })
}

fn download_and_hash_to_file(url: &str, dest: &Path) -> Result<String, EditorError> {
    let mut resp = ureq::get(url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| EditorError::Http {
            url: url.to_owned(),
            message: e.to_string(),
        })?;
    let mut reader = resp.body_mut().as_reader();
    let mut file = File::create(dest).map_err(|e| EditorError::Io {
        path: dest.to_owned(),
        message: e.to_string(),
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 16 * 1024];
    let mut total: u64 = 0;

    loop {
        let n = reader.read(&mut buf).map_err(|e| EditorError::Io {
            path: dest.to_owned(),
            message: e.to_string(),
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_RELEASE_DOWNLOAD_BYTES {
            return Err(EditorError::DownloadTooLarge);
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(|e| EditorError::Io {
            path: dest.to_owned(),
            message: e.to_string(),
        })?;
    }
    file.sync_all().map_err(|e| EditorError::Io {
        path: dest.to_owned(),
        message: e.to_string(),
    })?;

    Ok(hex_lower(&hasher.finalize()))
}

fn resolve_expected_sha256(
    asset: &GitHubReleaseAsset,
    all_assets: &[GitHubReleaseAsset],
) -> Result<String, EditorError> {
    if let Some(digest) = &asset.digest {
        let trimmed = digest
            .trim()
            .strip_prefix("sha256:")
            .unwrap_or(digest.trim());
        if is_valid_sha256_hex(trimmed) {
            return Ok(trimmed.to_ascii_lowercase());
        }
    }

    let sidecar_name = format!("{}.sha256", asset.name);
    let checksum_asset = all_assets.iter().find(|a| {
        a.name == sidecar_name
            || a.name.eq_ignore_ascii_case("SHA256SUMS")
            || a.name.eq_ignore_ascii_case("SHA256SUMS.txt")
    });

    if let Some(sum_asset) = checksum_asset {
        let mut resp = ureq::get(&sum_asset.browser_download_url)
            .header("User-Agent", USER_AGENT)
            .call()
            .map_err(|e| EditorError::Http {
                url: sum_asset.browser_download_url.clone(),
                message: e.to_string(),
            })?;
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| EditorError::Http {
                url: sum_asset.browser_download_url.clone(),
                message: e.to_string(),
            })?;
        if let Some(found) = parse_sha256_manifest(&text, &asset.name) {
            return Ok(found);
        }
    }

    Err(EditorError::MissingChecksum {
        asset_name: asset.name.clone(),
    })
}

fn parse_sha256_manifest(manifest: &str, asset_name: &str) -> Option<String> {
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        if !is_valid_sha256_hex(hash) {
            continue;
        }
        match parts.next() {
            None => return Some(hash.to_ascii_lowercase()),
            Some(file) => {
                let clean = file.trim_start_matches('*');
                if clean == asset_name || clean.ends_with(&format!("/{asset_name}")) {
                    return Some(hash.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

fn select_platform_asset(assets: &[GitHubReleaseAsset]) -> Option<&GitHubReleaseAsset> {
    let os_tokens: &[&str] = match std::env::consts::OS {
        "linux" => &["linux", "appimage"],
        "macos" => &["macos", "darwin", "apple", "dmg"],
        "windows" => &["windows", "win64", "win32", "msi", "exe"],
        _ => return None,
    };
    let arch_tokens: &[&str] = match std::env::consts::ARCH {
        "x86_64" => &["x86_64", "amd64", "x64", "universal"],
        "aarch64" => &["aarch64", "arm64", "universal"],
        _ => &[],
    };

    assets.iter().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        if lower.ends_with(".sha256")
            || lower.contains("sha256sums")
            || lower.ends_with(".sig")
            || lower.ends_with(".asc")
        {
            return false;
        }
        let os_ok = os_tokens.iter().any(|t| lower.contains(t));
        let arch_ok = arch_tokens.is_empty() || arch_tokens.iter().any(|t| lower.contains(t));
        os_ok && arch_ok
    })
}

fn normalized_args_template(template: &[String]) -> Vec<String> {
    if template.is_empty() {
        vec!["{file}".to_owned()]
    } else {
        template.to_vec()
    }
}

fn photocraft_binary_name() -> &'static str {
    if cfg!(windows) {
        "photocraft.exe"
    } else {
        "photocraft"
    }
}

fn is_existing_executable(path: &Path) -> bool {
    path.is_file()
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Helper to read a file's SHA-256 hex digest (used for tests and diagnostics).
pub fn sha256_file_hex(path: &Path) -> Result<String, io::Error> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    Ok(hex_lower(&hasher.finalize()))
}
