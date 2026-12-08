use std::cmp::Ordering;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use thiserror::Error;

pub const DEFAULT_REPO: &str = "heirloomlogic/Fusspot";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const MAX_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum UpdateError {
    #[error(
        "no prebuilt binary is available for {os}/{arch}; update via `cargo install --git https://github.com/heirloomlogic/Fusspot --force`"
    )]
    UnsupportedTarget { os: String, arch: String },
    #[error("invalid version or release tag {0:?}")]
    InvalidVersion(String),
    #[error("{0}")]
    Http(String),
    #[error("could not determine latest release tag from {0}")]
    MissingReleaseTag(String),
    #[error("SHA256SUMS.txt does not contain a valid checksum entry for {archive}")]
    MissingChecksum { archive: String },
    #[error("checksum mismatch for {archive}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        archive: String,
        expected: String,
        actual: String,
    },
    #[error("failed to extract release archive: {0}")]
    ExtractFailed(String),
    #[error(
        "permission denied writing to {}; re-run with write permissions (for example `sudo fuss update`) or update via Cargo",
        dir.display()
    )]
    PermissionDenied { dir: PathBuf },
    #[error("I/O error at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

pub fn current_target_triple() -> Option<&'static str> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some("aarch64-apple-darwin")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("x86_64-unknown-linux-gnu")
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        None
    }
}

pub fn normalize_release_tag(raw: &str) -> Result<String, UpdateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        return Err(UpdateError::InvalidVersion(raw.to_string()));
    }
    let body = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if body.is_empty()
        || body.starts_with('.')
        || !body
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        return Err(UpdateError::InvalidVersion(raw.to_string()));
    }
    Ok(format!("v{body}"))
}

pub fn extract_tag_from_release_url(url: &str) -> Option<String> {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let clean = without_query.trim_end_matches('/');
    let (_, tag) = clean.split_once("/releases/tag/")?;
    normalize_release_tag(tag).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Option<&'a str>,
}

fn parse_semver(raw: &str) -> Option<ParsedSemver<'_>> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = stripped.split_once('+').map(|(v, _)| v).unwrap_or(stripped);
    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, p)) => {
            if p.is_empty() {
                return None;
            }
            (c, Some(p))
        }
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(ParsedSemver {
        major,
        minor,
        patch,
        prerelease,
    })
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let parts_a: Vec<&str> = a.split('.').collect();
    let parts_b: Vec<&str> = b.split('.').collect();
    for (pa, pb) in parts_a.iter().zip(parts_b.iter()) {
        let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => pa.cmp(pb),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    parts_a.len().cmp(&parts_b.len())
}

pub fn compare_versions(current: &str, target: &str) -> Option<Ordering> {
    let a = parse_semver(current)?;
    let b = parse_semver(target)?;
    let core_ord = (a.major, a.minor, a.patch).cmp(&(b.major, b.minor, b.patch));
    if core_ord != Ordering::Equal {
        return Some(core_ord);
    }
    Some(match (a.prerelease, b.prerelease) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pa), Some(pb)) => compare_prerelease(pa, pb),
    })
}

pub fn parse_sha256sums(text: &str, archive_name: &str) -> Option<String> {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let hash = parts.next()?.trim();
        let rest = parts.next()?.trim();
        if rest.is_empty() {
            continue;
        }
        let filename = rest.trim_start_matches('*').trim_start_matches("./");
        if filename == archive_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub trait ReleaseTransport {
    fn resolve_latest_tag(&self, repo: &str) -> Result<String, UpdateError>;
    fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError>;
}

pub struct GitHubTransport {
    agent: ureq::Agent,
}

impl GitHubTransport {
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .build();
        Self { agent }
    }
}

impl Default for GitHubTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ReleaseTransport for GitHubTransport {
    fn resolve_latest_tag(&self, repo: &str) -> Result<String, UpdateError> {
        let url = format!("https://github.com/{repo}/releases/latest");
        let resp = self
            .agent
            .head(&url)
            .set("User-Agent", &format!("fusspot/{CURRENT_VERSION}"))
            .call()
            .map_err(|err| match err {
                ureq::Error::Status(status, _) => {
                    UpdateError::Http(format!("HEAD {url} returned HTTP {status}"))
                }
                ureq::Error::Transport(e) => {
                    UpdateError::Http(format!("failed to check latest release at {url}: {e}"))
                }
            })?;
        let final_url = resp.get_url().to_string();
        extract_tag_from_release_url(&final_url).ok_or(UpdateError::MissingReleaseTag(final_url))
    }

    fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
        let resp = self
            .agent
            .get(url)
            .set("User-Agent", &format!("fusspot/{CURRENT_VERSION}"))
            .call()
            .map_err(|err| match err {
                ureq::Error::Status(status, _) => {
                    UpdateError::Http(format!("GET {url} returned HTTP {status}"))
                }
                ureq::Error::Transport(e) => {
                    UpdateError::Http(format!("failed to download {url}: {e}"))
                }
            })?;

        let mut bytes = Vec::new();
        resp.into_reader()
            .take(MAX_DOWNLOAD_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| UpdateError::Http(format!("failed reading response from {url}: {e}")))?;

        if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
            return Err(UpdateError::Http(format!(
                "download from {url} exceeded {MAX_DOWNLOAD_BYTES} byte limit"
            )));
        }
        Ok(bytes)
    }
}

#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub repo: String,
    pub current_version: String,
    pub version: Option<String>,
    pub check: bool,
    pub force: bool,
    pub dry_run: bool,
    pub target_override: Option<String>,
    pub install_path_override: Option<PathBuf>,
}

impl Default for UpdateOptions {
    fn default() -> Self {
        Self {
            repo: DEFAULT_REPO.to_string(),
            current_version: CURRENT_VERSION.to_string(),
            version: None,
            check: false,
            force: false,
            dry_run: false,
            target_override: None,
            install_path_override: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    UpToDate {
        current: String,
        latest: String,
    },
    NewerThanLatest {
        current: String,
        latest: String,
    },
    UpdateAvailable {
        current: String,
        target: String,
        target_triple: Option<String>,
    },
    DryRun {
        current: String,
        target: String,
        target_triple: String,
        install_path: PathBuf,
        archive_url: String,
    },
    Updated {
        previous: String,
        version: String,
        installed_paths: Vec<PathBuf>,
    },
}

fn map_write_io_err(path: &Path, dir: &Path, source: std::io::Error) -> UpdateError {
    if source.kind() == ErrorKind::PermissionDenied {
        UpdateError::PermissionDenied {
            dir: dir.to_path_buf(),
        }
    } else {
        UpdateError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

fn atomic_replace_binary(dest: &Path, bytes: &[u8]) -> Result<(), UpdateError> {
    let dest_dir = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let mut tmp =
        NamedTempFile::new_in(dest_dir).map_err(|e| map_write_io_err(dest, dest_dir, e))?;
    tmp.write_all(bytes)
        .and_then(|()| tmp.flush())
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| map_write_io_err(tmp.path(), dest_dir, e))?;

    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755))
        .map_err(|e| map_write_io_err(tmp.path(), dest_dir, e))?;

    tmp.persist(dest)
        .map_err(|e| map_write_io_err(dest, dest_dir, e.error))?;
    Ok(())
}

fn extract_binary_from_archive(
    archive_bytes: &[u8],
    archive_name: &str,
    tag: &str,
    target_triple: &str,
) -> Result<Vec<u8>, UpdateError> {
    let temp_dir = tempfile::tempdir().map_err(|source| UpdateError::Io {
        path: std::env::temp_dir(),
        source,
    })?;
    let archive_path = temp_dir.path().join(archive_name);
    fs::write(&archive_path, archive_bytes).map_err(|source| UpdateError::Io {
        path: archive_path.clone(),
        source,
    })?;

    let output = Command::new("tar")
        .arg("-xzf")
        .arg(&archive_path)
        .arg("-C")
        .arg(temp_dir.path())
        .output()
        .map_err(|e| UpdateError::ExtractFailed(format!("failed to invoke tar: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("tar exited with {}", output.status)
        } else {
            stderr
        };
        return Err(UpdateError::ExtractFailed(detail));
    }

    let expected_rel = format!("fusspot-{tag}-{target_triple}/fuss");
    let extracted_bin = temp_dir.path().join(&expected_rel);
    let meta = fs::symlink_metadata(&extracted_bin).map_err(|_| {
        UpdateError::ExtractFailed(format!(
            "missing expected binary '{expected_rel}' in archive"
        ))
    })?;
    if !meta.file_type().is_file() {
        return Err(UpdateError::ExtractFailed(format!(
            "extracted '{expected_rel}' is not a regular file"
        )));
    }
    if meta.len() == 0 {
        return Err(UpdateError::ExtractFailed(format!(
            "extracted '{expected_rel}' is empty"
        )));
    }

    fs::read(&extracted_bin).map_err(|source| UpdateError::Io {
        path: extracted_bin,
        source,
    })
}

pub fn run_update(
    opts: &UpdateOptions,
    transport: &dyn ReleaseTransport,
) -> Result<UpdateOutcome, UpdateError> {
    let explicit_version = opts
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("latest"));

    let target_tag = match explicit_version {
        Some(ver) => normalize_release_tag(ver)?,
        None => transport.resolve_latest_tag(&opts.repo)?,
    };

    if !opts.force {
        if let Some(ord) = compare_versions(&opts.current_version, &target_tag) {
            match ord {
                Ordering::Equal => {
                    return Ok(UpdateOutcome::UpToDate {
                        current: opts.current_version.clone(),
                        latest: target_tag,
                    });
                }
                Ordering::Greater if explicit_version.is_none() => {
                    return Ok(UpdateOutcome::NewerThanLatest {
                        current: opts.current_version.clone(),
                        latest: target_tag,
                    });
                }
                _ => {}
            }
        }
    }

    let target_triple_opt = match &opts.target_override {
        Some(s) if s.is_empty() => None,
        Some(s) => Some(s.clone()),
        None => current_target_triple().map(str::to_string),
    };

    if opts.check {
        return Ok(UpdateOutcome::UpdateAvailable {
            current: opts.current_version.clone(),
            target: target_tag,
            target_triple: target_triple_opt,
        });
    }

    let target_triple = target_triple_opt.ok_or_else(|| UpdateError::UnsupportedTarget {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
    })?;

    let raw_install = match &opts.install_path_override {
        Some(p) => p.clone(),
        None => std::env::current_exe().map_err(|source| UpdateError::Io {
            path: PathBuf::from("current_exe"),
            source,
        })?,
    };
    let install_path = fs::canonicalize(&raw_install).unwrap_or(raw_install);

    let archive_name = format!("fusspot-{target_tag}-{target_triple}.tar.gz");
    let base_url = format!(
        "https://github.com/{}/releases/download/{target_tag}",
        opts.repo
    );
    let archive_url = format!("{base_url}/{archive_name}");
    let sums_url = format!("{base_url}/SHA256SUMS.txt");

    if opts.dry_run {
        return Ok(UpdateOutcome::DryRun {
            current: opts.current_version.clone(),
            target: target_tag,
            target_triple,
            install_path,
            archive_url,
        });
    }

    let sums_bytes = transport.download_bytes(&sums_url)?;
    let sums_text = String::from_utf8_lossy(&sums_bytes);
    let expected_sha = parse_sha256sums(&sums_text, &archive_name).ok_or_else(|| {
        UpdateError::MissingChecksum {
            archive: archive_name.clone(),
        }
    })?;

    let archive_bytes = transport.download_bytes(&archive_url)?;
    let actual_sha = sha256_hex(&archive_bytes);
    if actual_sha != expected_sha {
        return Err(UpdateError::ChecksumMismatch {
            archive: archive_name,
            expected: expected_sha,
            actual: actual_sha,
        });
    }

    let binary_bytes =
        extract_binary_from_archive(&archive_bytes, &archive_name, &target_tag, &target_triple)?;

    atomic_replace_binary(&install_path, &binary_bytes)?;
    let mut installed_paths = vec![install_path.clone()];

    if let Some(dest_dir) = install_path.parent() {
        let sibling_name = match install_path.file_name().and_then(|n| n.to_str()) {
            Some("fuss") => Some("fusspot"),
            Some("fusspot") => Some("fuss"),
            _ => None,
        };
        if let Some(name) = sibling_name {
            let sibling_path = dest_dir.join(name);
            if let Ok(meta) = fs::symlink_metadata(&sibling_path) {
                if meta.file_type().is_file() {
                    atomic_replace_binary(&sibling_path, &binary_bytes)?;
                    installed_paths.push(sibling_path);
                }
            }
        }
    }

    Ok(UpdateOutcome::Updated {
        previous: opts.current_version.clone(),
        version: target_tag,
        installed_paths,
    })
}
