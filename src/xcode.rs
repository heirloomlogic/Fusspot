use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum XcodeError {
    #[error(
        "DEVELOPER_DIR={0} is a Beta or invalid Xcode; App Store Connect rejects Beta Xcode submissions.\n       Unset DEVELOPER_DIR to auto-select a GM Xcode, point DEVELOPER_DIR at a GM Xcode, or set ALLOW_BETA_XCODE=1 for TestFlight-only builds."
    )]
    ExplicitBetaOrInvalid(String),
    #[error(
        "Active xcode-select ({active}) is not a public (GM) Xcode and no GM Xcode.app was found in {search_root}.\n       Install a public (GM) Xcode from the Mac App Store or developer.apple.com, or set ALLOW_BETA_XCODE=1 for TestFlight-only builds."
    )]
    NoGmXcodeFound { active: String, search_root: String },
    #[error("ALLOW_BETA_XCODE is set, but no DEVELOPER_DIR or active xcode-select path could be resolved")]
    NoActiveDeveloperDir,
    #[error("missing {plist} in {platform} archive.")]
    MissingArchivePlist { platform: String, plist: PathBuf },
    #[error(
        "{platform} archive ({app_name}) was built with a Beta Xcode (DTXcodeBuild={build}). Refusing upload."
    )]
    BetaArchiveDetected {
        platform: String,
        app_name: String,
        build: String,
    },
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone)]
pub struct XcodeResolveOptions {
    pub allow_beta: bool,
    pub search_root: PathBuf,
    pub active_dir: Option<PathBuf>,
    pub developer_dir: Option<PathBuf>,
}

impl Default for XcodeResolveOptions {
    fn default() -> Self {
        Self {
            allow_beta: false,
            search_root: PathBuf::from("/Applications"),
            active_dir: None,
            developer_dir: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedXcode {
    pub developer_dir: PathBuf,
    pub app_path: Option<PathBuf>,
    pub short_version: Option<String>,
    pub build_version: Option<String>,
    pub is_beta: bool,
    pub notices: Vec<String>,
}

pub fn read_plist_string(plist_path: &Path, key: &str) -> Option<String> {
    let val = plist::Value::from_file(plist_path).ok()?;
    val.as_dictionary()?
        .get(key)
        .and_then(|v| v.as_string())
        .map(|s| s.to_string())
}

pub fn is_seed_build_version(build: &str) -> bool {
    // Apple Xcode seed builds embed '5' at the third/letter+5 position: e.g. 27C5035i
    let re = Regex::new(r"^[0-9]+[A-Z]5[0-9]{3}").expect("valid regex");
    re.is_match(build)
}

/// Returns true if the given `Xcode*.app` bundle is a Beta/Seed release.
pub fn is_beta_xcode(app: &Path) -> bool {
    if let Some(name) = app.file_name().and_then(|n| n.to_str()) {
        if name.to_ascii_lowercase().contains("beta") {
            return true;
        }
    }
    let info_plist = app.join("Contents/Info.plist");
    for key in ["CFBundleIconName", "CFBundleIconFile"] {
        if read_plist_string(&info_plist, key).as_deref() == Some("XcodeBeta") {
            return true;
        }
    }
    let version_plist = app.join("Contents/version.plist");
    if let Some(build) = read_plist_string(&version_plist, "ProductBuildVersion") {
        if is_seed_build_version(&build) {
            return true;
        }
    }
    false
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

fn parse_version_tuple(ver: &str) -> (u64, u64, u64) {
    let mut parts = ver.split('.');
    let parse_part =
        |s: Option<&str>| -> u64 { s.and_then(|raw| raw.parse::<u64>().ok()).unwrap_or(0) };
    (
        parse_part(parts.next()),
        parse_part(parts.next()),
        parse_part(parts.next()),
    )
}

pub fn find_newest_gm_xcode(search_root: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(search_root).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("Xcode") && name.ends_with(".app"))
        })
        .collect();
    candidates.sort();

    let mut best: Option<(PathBuf, (u64, u64, u64))> = None;
    for cand in candidates {
        if !cand.is_dir() {
            continue;
        }
        if !is_executable_file(&cand.join("Contents/Developer/usr/bin/xcodebuild")) {
            continue;
        }
        let info_plist = cand.join("Contents/Info.plist");
        if !info_plist.is_file() {
            continue;
        }
        if is_beta_xcode(&cand) {
            continue;
        }
        let ver = read_plist_string(&info_plist, "CFBundleShortVersionString")
            .unwrap_or_else(|| "0".to_string());
        let score = parse_version_tuple(&ver);
        match &best {
            Some((_, best_score)) if score <= *best_score => {}
            _ => best = Some((cand, score)),
        }
    }
    best.map(|(path, _)| path)
}

pub fn xcode_select_path() -> Option<PathBuf> {
    let output = Command::new("xcode-select").arg("-p").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if raw.is_empty() {
        None
    } else {
        Some(PathBuf::from(raw))
    }
}

fn trim_trailing_slash(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() && s.starts_with('/') {
        PathBuf::from("/")
    } else {
        PathBuf::from(trimmed)
    }
}

fn app_from_developer_dir(dev_dir: &Path) -> Option<PathBuf> {
    let s = dev_dir.to_string_lossy();
    s.strip_suffix("/Contents/Developer").map(PathBuf::from)
}

pub fn resolve_gm_xcode(opts: &XcodeResolveOptions) -> Result<ResolvedXcode, XcodeError> {
    let (explicit, dev_dir_opt) = match &opts.developer_dir {
        Some(d) if !d.as_os_str().is_empty() => (true, Some(d.clone())),
        _ => (
            false,
            opts.active_dir
                .clone()
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(xcode_select_path),
        ),
    };

    if opts.allow_beta {
        let dev_dir = dev_dir_opt
            .map(|p| trim_trailing_slash(&p))
            .ok_or(XcodeError::NoActiveDeveloperDir)?;
        let app_path = app_from_developer_dir(&dev_dir);
        let short_version = app_path.as_ref().and_then(|a| {
            read_plist_string(&a.join("Contents/Info.plist"), "CFBundleShortVersionString")
        });
        let build_version = app_path.as_ref().and_then(|a| {
            read_plist_string(&a.join("Contents/version.plist"), "ProductBuildVersion")
        });
        let is_beta = app_path.as_ref().is_some_and(|a| is_beta_xcode(a));
        return Ok(ResolvedXcode {
            developer_dir: dev_dir,
            app_path,
            short_version,
            build_version,
            is_beta,
            notices: vec![
                "Warning: ALLOW_BETA_XCODE=1 — App Store Review rejects Beta Xcode builds."
                    .to_string(),
            ],
        });
    }

    if let Some(raw_dir) = &dev_dir_opt {
        let dev_dir = trim_trailing_slash(raw_dir);
        if let Some(app) = app_from_developer_dir(&dev_dir) {
            let xcodebuild = dev_dir.join("usr/bin/xcodebuild");
            let info_plist = app.join("Contents/Info.plist");
            if is_executable_file(&xcodebuild) && info_plist.is_file() && !is_beta_xcode(&app) {
                let short_version = read_plist_string(&info_plist, "CFBundleShortVersionString");
                let build_version =
                    read_plist_string(&app.join("Contents/version.plist"), "ProductBuildVersion");
                let notice = format!(
                    "Using GM Xcode {} ({}) at {}",
                    short_version.as_deref().unwrap_or("?"),
                    build_version.as_deref().unwrap_or("?"),
                    dev_dir.display()
                );
                return Ok(ResolvedXcode {
                    developer_dir: dev_dir,
                    app_path: Some(app),
                    short_version,
                    build_version,
                    is_beta: false,
                    notices: vec![notice],
                });
            }
        }
    }

    let dev_display = dev_dir_opt
        .as_ref()
        .map(|p| trim_trailing_slash(p).display().to_string())
        .unwrap_or_default();

    if explicit {
        return Err(XcodeError::ExplicitBetaOrInvalid(dev_display));
    }

    let best =
        find_newest_gm_xcode(&opts.search_root).ok_or_else(|| XcodeError::NoGmXcodeFound {
            active: dev_display.clone(),
            search_root: opts.search_root.display().to_string(),
        })?;

    let best_dev = best.join("Contents/Developer");
    let short_version = read_plist_string(
        &best.join("Contents/Info.plist"),
        "CFBundleShortVersionString",
    );
    let build_version =
        read_plist_string(&best.join("Contents/version.plist"), "ProductBuildVersion");
    let notice = format!(
        "Active xcode-select ({}) is not a public (GM) Xcode; using GM Xcode {} ({}) at {}",
        dev_display,
        short_version.as_deref().unwrap_or("?"),
        build_version.as_deref().unwrap_or("?"),
        best_dev.display()
    );
    Ok(ResolvedXcode {
        developer_dir: best_dev,
        app_path: Some(best),
        short_version,
        build_version,
        is_beta: false,
        notices: vec![notice],
    })
}

pub fn check_archive_xcode(
    platform: &str,
    archive_path: &Path,
    allow_beta: bool,
) -> Result<(), XcodeError> {
    if allow_beta {
        return Ok(());
    }
    let apps_dir = archive_path.join("Products/Applications");
    let entries = match fs::read_dir(&apps_dir) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    let mut apps: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext == "app")
        })
        .collect();
    apps.sort();

    for app in apps {
        let plist_path = if platform == "mac" {
            app.join("Contents/Info.plist")
        } else {
            app.join("Info.plist")
        };
        if !plist_path.is_file() {
            return Err(XcodeError::MissingArchivePlist {
                platform: platform.to_string(),
                plist: plist_path,
            });
        }
        if let Some(dtxcode_build) = read_plist_string(&plist_path, "DTXcodeBuild") {
            if is_seed_build_version(&dtxcode_build) {
                let app_name = app
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("App.app")
                    .to_string();
                return Err(XcodeError::BetaArchiveDetected {
                    platform: platform.to_string(),
                    app_name,
                    build: dtxcode_build,
                });
            }
        }
    }
    Ok(())
}

pub fn maybe_clear_derived_data(
    derived_data: &Path,
    stamp_path: &Path,
    xcode_build: Option<&str>,
) -> Result<bool, XcodeError> {
    let Some(build) = xcode_build.filter(|b| !b.is_empty()) else {
        return Ok(false);
    };
    if !derived_data.exists() {
        return Ok(false);
    }
    let existing = fs::read_to_string(stamp_path)
        .ok()
        .map(|s| s.trim().to_string());
    if existing.as_deref() == Some(build) {
        return Ok(false);
    }
    fs::remove_dir_all(derived_data).map_err(|source| XcodeError::Io {
        path: derived_data.to_path_buf(),
        source,
    })?;
    Ok(true)
}

pub fn write_derived_data_stamp(
    stamp_path: &Path,
    xcode_build: Option<&str>,
) -> Result<(), XcodeError> {
    let Some(build) = xcode_build.filter(|b| !b.is_empty()) else {
        return Ok(());
    };
    if let Some(parent) = stamp_path.parent() {
        fs::create_dir_all(parent).map_err(|source| XcodeError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    fs::write(stamp_path, format!("{build}\n")).map_err(|source| XcodeError::Io {
        path: stamp_path.to_path_buf(),
        source,
    })?;
    Ok(())
}
