use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, Cursor, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

use crate::app_check::{
    self, confirm_hard_warning, AppCheckError, AppCheckOptions, AppCheckReport,
};
use crate::asc::testflight;
use crate::asc::{AscClient, AscCredentials, AscError};
use crate::catalog::{self, CatalogError};
use crate::config::{read_marketing_version, AppConfig, ConfigError, LoadedConfig, PlatformConfig};
use crate::xcode::{
    check_archive_xcode, maybe_clear_derived_data, read_plist_string, resolve_gm_xcode,
    write_derived_data_stamp, XcodeError, XcodeResolveOptions,
};

#[derive(Debug, Error)]
pub enum ReleaseError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Xcode(#[from] XcodeError),
    #[error(transparent)]
    Asc(#[from] AscError),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error(transparent)]
    AppCheck(#[from] AppCheckError),
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, Clone, Default)]
pub struct ReleaseOptions {
    pub platforms: Vec<String>,
    pub allow_dirty: bool,
    pub allow_beta_xcode: bool,
    pub allow_app_warnings: bool,
    pub beta_group: Option<String>,
    pub what_to_test: Option<String>,
    pub dry_run: bool,
    pub skip_upload: bool,
    pub skip_distribute: bool,
}

#[derive(Debug, Clone)]
pub struct TestFlightCommandOptions {
    pub build: u64,
    pub version: Option<String>,
    pub platforms: Vec<String>,
    pub beta_group: Option<String>,
    pub what_to_test: Option<String>,
}

pub fn split_platform_tokens(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in tokens {
        for piece in raw.split(|c: char| c.is_whitespace() || c == ',') {
            let trimmed = piece.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

pub fn default_destination(platform: &str) -> Result<&'static str, ReleaseError> {
    match platform {
        "ios" => Ok("generic/platform=iOS"),
        "mac" => Ok("generic/platform=macOS"),
        "tv" => Ok("generic/platform=tvOS"),
        "watch" => Ok("generic/platform=watchOS"),
        other => Err(ReleaseError::Failed(format!(
            "Unknown platform {other}; use ios, mac, tv, or watch."
        ))),
    }
}

pub fn resolve_release_platforms<'a>(
    configured: &'a BTreeMap<String, PlatformConfig>,
    requested: &[String],
) -> Result<Vec<(String, &'a PlatformConfig)>, ReleaseError> {
    let names: Vec<String> = if !requested.is_empty() {
        requested.to_vec()
    } else {
        let canonical = ["mac", "ios", "tv", "watch"];
        let mut defaults = Vec::new();
        for name in canonical {
            if let Some(cfg) = configured.get(name) {
                if cfg.default {
                    defaults.push(name.to_string());
                }
            }
        }
        for (name, cfg) in configured {
            if cfg.default && !defaults.iter().any(|n| n == name) {
                defaults.push(name.clone());
            }
        }
        defaults
    };

    if names.is_empty() {
        return Err(ReleaseError::Failed(
            "No target platforms configured or requested.".to_string(),
        ));
    }

    let mut resolved = Vec::with_capacity(names.len());
    for name in names {
        let cfg = configured.get(&name).ok_or_else(|| {
            ReleaseError::Failed(format!(
                "Unknown platform '{name}'; configured platforms: {}",
                configured.keys().cloned().collect::<Vec<_>>().join(", ")
            ))
        })?;
        if let Some(reason) = &cfg.disabled_reason {
            return Err(ReleaseError::Failed(reason.clone()));
        }
        if cfg.scheme.as_deref().unwrap_or("").is_empty() {
            return Err(ReleaseError::Failed(format!(
                "Platform '{name}' has no scheme configured in fusspot.toml."
            )));
        }
        resolved.push((name, cfg));
    }
    Ok(resolved)
}

pub fn build_export_options_plist(team_id: &str) -> plist::Value {
    let mut dict = plist::Dictionary::new();
    dict.insert(
        "method".to_string(),
        plist::Value::String("app-store-connect".to_string()),
    );
    dict.insert(
        "destination".to_string(),
        plist::Value::String("upload".to_string()),
    );
    dict.insert(
        "teamID".to_string(),
        plist::Value::String(team_id.to_string()),
    );
    dict.insert(
        "signingStyle".to_string(),
        plist::Value::String("automatic".to_string()),
    );
    dict.insert(
        "manageAppVersionAndBuildNumber".to_string(),
        plist::Value::Boolean(false),
    );
    dict.insert("uploadSymbols".to_string(), plist::Value::Boolean(true));
    dict.insert(
        "testFlightInternalTestingOnly".to_string(),
        plist::Value::Boolean(false),
    );
    plist::Value::Dictionary(dict)
}

pub fn run_testflight_only(
    loaded: &LoadedConfig,
    opts: TestFlightCommandOptions,
) -> Result<(), ReleaseError> {
    let app = loaded.require_app()?;
    let version = match opts.version {
        Some(v) => v,
        None => read_marketing_version(&loaded.repo_root, app)?,
    };
    let resolved = resolve_release_platforms(&loaded.config.platforms, &opts.platforms)?;
    let platforms: Vec<String> = resolved.into_iter().map(|(name, _)| name).collect();
    let group = opts.beta_group.unwrap_or_else(|| app.beta_group.clone());

    let creds = AscCredentials::from_env()?;
    let client = AscClient::new(creds);
    let mut stdout = std::io::stdout();
    testflight::distribute(
        &client,
        &app.bundle_id,
        &version,
        opts.build,
        &platforms,
        &group,
        opts.what_to_test.as_deref(),
        &mut stdout,
    )?;
    Ok(())
}

pub fn gate_release_app_checks<R: BufRead, W1: Write, W2: Write>(
    report: &AppCheckReport,
    dry_run: bool,
    allow_app_warnings: bool,
    is_interactive: bool,
    reader: &mut R,
    out: &mut W1,
    err: &mut W2,
) -> Result<(), ReleaseError> {
    if !report.has_warnings() {
        let _ = writeln!(
            out,
            "app checks ok: scanned {} Swift file(s)",
            report.files_scanned
        );
        return Ok(());
    }

    if dry_run {
        let _ = write!(err, "{}", report.format_hard_warning());
        let _ = writeln!(
            err,
            "Dry run: release would pause for confirmation [y/N] (or pass --allow-app-warnings)."
        );
        return Ok(());
    }

    if allow_app_warnings {
        let _ = write!(err, "{}", report.format_hard_warning());
        let _ = writeln!(
            err,
            "Proceeding because --allow-app-warnings / ALLOW_APP_WARNINGS=1 is set."
        );
        return Ok(());
    }

    let proceed = confirm_hard_warning(report, is_interactive, reader, err)
        .map_err(|e| ReleaseError::Failed(format!("failed to read confirmation response: {e}")))?;
    if proceed {
        let _ = writeln!(err, "Proceeding with release at user's request.");
        Ok(())
    } else {
        Err(ReleaseError::Failed(
            "Release aborted after app inspection warning(s).".to_string(),
        ))
    }
}

pub fn run_release(loaded: &LoadedConfig, opts: ReleaseOptions) -> Result<(), ReleaseError> {
    let app = loaded.require_app()?;
    let resolved_platforms = resolve_release_platforms(&loaded.config.platforms, &opts.platforms)?;
    let platform_names: Vec<String> = resolved_platforms.iter().map(|(n, _)| n.clone()).collect();
    let version = read_marketing_version(&loaded.repo_root, app)?;
    let group_name = opts
        .beta_group
        .clone()
        .unwrap_or_else(|| app.beta_group.clone());

    if !opts.allow_dirty {
        ensure_clean_git_tree(&loaded.repo_root)?;
    }

    let xcode_opts = XcodeResolveOptions {
        allow_beta: opts.allow_beta_xcode,
        search_root: std::env::var_os("XCODE_SEARCH_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/Applications")),
        active_dir: std::env::var_os("XCODE_ACTIVE_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        developer_dir: std::env::var_os("DEVELOPER_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    };
    let resolved_xcode = resolve_gm_xcode(&xcode_opts)?;
    for notice in &resolved_xcode.notices {
        eprintln!("{notice}");
    }

    if let Some(catalog_rel) = &loaded.config.checks.string_catalog {
        let catalog_path = loaded.resolve_path(catalog_rel);
        let pbxproj_path = loaded
            .config
            .checks
            .pbxproj
            .as_ref()
            .map(|p| loaded.resolve_path(p))
            .unwrap_or_else(|| loaded.resolve_path(&app.project).join("project.pbxproj"));
        let report = catalog::check_catalog(&catalog_path, &pbxproj_path)?;
        println!(
            "catalog ok: {} keys x {} languages, all translated",
            report.key_count, report.region_count
        );
    }

    let app_report = app_check::check_app(&AppCheckOptions {
        repo_root: loaded.repo_root.clone(),
        source_dirs: loaded.config.checks.app_source_dirs.clone(),
        platforms: platform_names.clone(),
        check_review_prompt: loaded.config.checks.review_prompt,
        check_redeem_code: loaded.config.checks.redeem_code,
        review_prompt_patterns: loaded.config.checks.review_prompt_patterns.clone(),
        redeem_code_patterns: loaded.config.checks.redeem_code_patterns.clone(),
    })?;
    {
        let stdin = std::io::stdin();
        let is_interactive = stdin.is_terminal();
        let mut reader = stdin.lock();
        let mut out = std::io::stdout();
        let mut err = std::io::stderr();
        gate_release_app_checks(
            &app_report,
            opts.dry_run,
            opts.allow_app_warnings,
            is_interactive,
            &mut reader,
            &mut out,
            &mut err,
        )?;
    }

    if opts.dry_run {
        println!(
            "Dry run: would release {} ({}) from {} for: {}",
            app.bundle_id,
            version,
            git_short_head(&loaded.repo_root),
            platform_names.join(" ")
        );
        println!(
            "  Xcode DEVELOPER_DIR: {}",
            resolved_xcode.developer_dir.display()
        );
        for (name, cfg) in &resolved_platforms {
            let scheme = cfg.scheme.as_deref().unwrap_or("");
            let dest = cfg
                .destination
                .as_deref()
                .map(Ok)
                .unwrap_or_else(|| default_destination(name))?;
            println!("  - {name}: scheme={scheme}, destination={dest}");
        }
        return Ok(());
    }

    let derived_data = loaded.resolve_path(&app.derived_data);
    let stamp_path = derived_data
        .parent()
        .unwrap_or(&loaded.repo_root)
        .join(".derived-data-xcode-build");
    if maybe_clear_derived_data(
        &derived_data,
        &stamp_path,
        resolved_xcode.build_version.as_deref(),
    )? {
        eprintln!(
            "Clearing {} built by a different Xcode…",
            derived_data.display()
        );
    }

    run_pre_build(&loaded.repo_root, &app.pre_build)?;

    let creds = AscCredentials::from_env()?;
    let client = AscClient::new(creds);
    let mut stdout = std::io::stdout();
    testflight::preflight(
        &client,
        &app.bundle_id,
        &version,
        &platform_names,
        &group_name,
        opts.what_to_test.as_deref(),
        &mut stdout,
    )?;
    let build = testflight::next_build(&client, &app.bundle_id)?;
    let short_sha = git_short_head(&loaded.repo_root);
    println!(
        "Releasing {version} ({build}) from {short_sha} for: {}",
        platform_names.join(" ")
    );

    let out_dir = loaded.resolve_path(&app.release_output);
    if out_dir.exists() {
        fs::remove_dir_all(&out_dir).map_err(|e| {
            ReleaseError::Failed(format!("failed to clean {}: {e}", out_dir.display()))
        })?;
    }
    fs::create_dir_all(&out_dir).map_err(|e| {
        ReleaseError::Failed(format!("failed to create {}: {e}", out_dir.display()))
    })?;

    write_derived_data_stamp(&stamp_path, resolved_xcode.build_version.as_deref())?;

    let export_plist_path = out_dir.join("ExportOptions.plist");
    build_export_options_plist(&app.team_id)
        .to_file_xml(&export_plist_path)
        .map_err(|e| {
            ReleaseError::Failed(format!(
                "failed to write {}: {e}",
                export_plist_path.display()
            ))
        })?;

    let project_path = loaded.resolve_path(&app.project);
    let auth_args = [
        "-allowProvisioningUpdates".to_string(),
        "-authenticationKeyPath".to_string(),
        client.key_path().display().to_string(),
        "-authenticationKeyID".to_string(),
        client.key_id().to_string(),
        "-authenticationKeyIssuerID".to_string(),
        client.issuer_id().to_string(),
    ];

    for (platform, plat_cfg) in &resolved_platforms {
        let scheme = plat_cfg.scheme.as_deref().unwrap_or("");
        let destination = plat_cfg
            .destination
            .as_deref()
            .map(Ok)
            .unwrap_or_else(|| default_destination(platform))?;
        let archive_path = out_dir.join(format!("{platform}.xcarchive"));

        println!("Archiving {scheme} for {destination}…");
        let mut cmd = Command::new("xcodebuild");
        cmd.current_dir(&loaded.repo_root)
            .env("DEVELOPER_DIR", &resolved_xcode.developer_dir)
            .arg("-quiet")
            .arg("-project")
            .arg(&project_path)
            .arg("-scheme")
            .arg(scheme)
            .arg("-configuration")
            .arg("Release")
            .arg("-derivedDataPath")
            .arg(&derived_data)
            .arg("-destination")
            .arg(destination)
            .arg("-archivePath")
            .arg(&archive_path)
            .args(&app.archive_flags)
            .args(&auth_args)
            .arg(format!("MARKETING_VERSION={version}"))
            .arg(format!("CURRENT_PROJECT_VERSION={build}"))
            .arg("archive");

        let status = cmd
            .status()
            .map_err(|e| ReleaseError::Failed(format!("failed to execute xcodebuild: {e}")))?;
        if !status.success() {
            return Err(ReleaseError::Failed(format!(
                "xcodebuild archive failed for {platform} (exit {status})"
            )));
        }

        verify_archive_bundle(platform, &archive_path, app, plat_cfg)?;
        check_archive_xcode(platform, &archive_path, opts.allow_beta_xcode)?;
    }

    if opts.skip_upload {
        println!(
            "Skipping export/upload (--skip-upload). Archives written to {}",
            out_dir.display()
        );
        return Ok(());
    }

    for (platform, _) in &resolved_platforms {
        let archive_path = out_dir.join(format!("{platform}.xcarchive"));
        let export_path = out_dir.join(platform);
        println!("Uploading {platform}…");
        let status = Command::new("xcodebuild")
            .current_dir(&loaded.repo_root)
            .env("DEVELOPER_DIR", &resolved_xcode.developer_dir)
            .arg("-quiet")
            .arg("-exportArchive")
            .arg("-archivePath")
            .arg(&archive_path)
            .arg("-exportOptionsPlist")
            .arg(&export_plist_path)
            .arg("-exportPath")
            .arg(&export_path)
            .args(&auth_args)
            .status()
            .map_err(|e| {
                ReleaseError::Failed(format!("failed to run xcodebuild -exportArchive: {e}"))
            })?;
        if !status.success() {
            return Err(ReleaseError::Failed(format!(
                "xcodebuild -exportArchive failed for {platform} (exit {status})"
            )));
        }
    }

    if opts.skip_distribute {
        println!(
            "Skipping TestFlight distribution (--skip-distribute). Finish later with `fuss testflight {build}`."
        );
        return Ok(());
    }

    testflight::distribute(
        &client,
        &app.bundle_id,
        &version,
        build,
        &platform_names,
        &group_name,
        opts.what_to_test.as_deref(),
        &mut stdout,
    )?;
    Ok(())
}

fn ensure_clean_git_tree(repo_root: &Path) -> Result<(), ReleaseError> {
    let output = Command::new("git")
        .current_dir(repo_root)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|e| ReleaseError::Failed(format!("failed to run git status: {e}")))?;
    if !output.status.success() {
        return Err(ReleaseError::Failed(format!(
            "git status failed in {}: {}",
            repo_root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    if !String::from_utf8_lossy(&output.stdout).trim().is_empty() {
        return Err(ReleaseError::Failed(
            "The working tree has uncommitted changes, so the build would not match any commit. Commit them, or set ALLOW_DIRTY=1."
                .to_string(),
        ));
    }
    Ok(())
}

fn git_short_head(repo_root: &Path) -> String {
    Command::new("git")
        .current_dir(repo_root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn run_pre_build(repo_root: &Path, commands: &[String]) -> Result<(), ReleaseError> {
    for raw in commands {
        println!("Running pre-build step: {raw}");
        let status = Command::new("sh")
            .current_dir(repo_root)
            .args(["-c", raw])
            .status()
            .map_err(|e| ReleaseError::Failed(format!("pre_build command '{raw}' failed: {e}")))?;
        if !status.success() {
            return Err(ReleaseError::Failed(format!(
                "pre_build command '{raw}' exited with {status}"
            )));
        }
    }
    Ok(())
}

pub fn find_archived_apps(archive_path: &Path) -> Result<Vec<PathBuf>, ReleaseError> {
    let apps_dir = archive_path.join("Products/Applications");
    let entries = fs::read_dir(&apps_dir).map_err(|e| {
        ReleaseError::Failed(format!(
            "cannot inspect archived apps in {}: {e}",
            apps_dir.display()
        ))
    })?;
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
    if apps.is_empty() {
        return Err(ReleaseError::Failed(format!(
            "no .app bundle found inside {}",
            apps_dir.display()
        )));
    }
    Ok(apps)
}

pub fn verify_archive_bundle(
    platform: &str,
    archive_path: &Path,
    app: &AppConfig,
    plat_cfg: &PlatformConfig,
) -> Result<(), ReleaseError> {
    let apps = find_archived_apps(archive_path)?;
    let main_app = &apps[0];

    for ext_rel in &plat_cfg.required_extensions {
        let ext_path = main_app.join(ext_rel);
        if !ext_path.is_dir() {
            return Err(ReleaseError::Failed(format!(
                "The {platform} archive has no {}.",
                ext_path.display()
            )));
        }
    }

    let is_mac = platform == "mac";
    let check_codesign = plat_cfg.verify_codesign.unwrap_or(is_mac);
    let check_hardened = plat_cfg.verify_hardened_runtime.unwrap_or(is_mac);
    let check_sandbox = plat_cfg.verify_sandbox.unwrap_or(is_mac);

    if check_codesign {
        verify_codesign_and_bundle_id(main_app, platform, &app.bundle_id)?;
    }
    if check_hardened {
        verify_hardened_runtime(main_app, platform)?;
    }
    if check_sandbox {
        verify_app_sandbox(main_app, platform)?;
    }
    Ok(())
}

fn verify_codesign_and_bundle_id(
    app_bundle: &Path,
    platform: &str,
    expected_bundle_id: &str,
) -> Result<(), ReleaseError> {
    let status = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(app_bundle)
        .status()
        .map_err(|e| ReleaseError::Failed(format!("failed to run codesign --verify: {e}")))?;
    if !status.success() {
        return Err(ReleaseError::Failed(format!(
            "{platform} archive failed codesign --verify --deep --strict: {}",
            app_bundle.display()
        )));
    }

    let info_plist = if platform == "mac" {
        app_bundle.join("Contents/Info.plist")
    } else {
        app_bundle.join("Info.plist")
    };
    let actual_id = read_plist_string(&info_plist, "CFBundleIdentifier").ok_or_else(|| {
        ReleaseError::Failed(format!(
            "missing CFBundleIdentifier in {}",
            info_plist.display()
        ))
    })?;
    if actual_id != expected_bundle_id {
        return Err(ReleaseError::Failed(format!(
            "{platform} bundle identifier is '{actual_id}', expected '{expected_bundle_id}'."
        )));
    }
    Ok(())
}

fn verify_hardened_runtime(app_bundle: &Path, platform: &str) -> Result<(), ReleaseError> {
    let output = Command::new("codesign")
        .arg("-dv")
        .arg(app_bundle)
        .output()
        .map_err(|e| ReleaseError::Failed(format!("failed to run codesign -dv: {e}")))?;
    if !output.status.success() {
        return Err(ReleaseError::Failed(format!(
            "codesign -dv failed for {platform}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let has_runtime = combined
        .lines()
        .any(|line| line.contains("flags=") && line.contains("(runtime)"));
    if !has_runtime {
        return Err(ReleaseError::Failed(format!(
            "Hardened runtime is off for {platform} archive ({}).",
            app_bundle.display()
        )));
    }
    Ok(())
}

fn verify_app_sandbox(app_bundle: &Path, platform: &str) -> Result<(), ReleaseError> {
    let output = Command::new("codesign")
        .args(["-d", "--entitlements", "-", "--xml"])
        .arg(app_bundle)
        .output()
        .map_err(|e| ReleaseError::Failed(format!("failed to read entitlements: {e}")))?;
    if !output.status.success() {
        return Err(ReleaseError::Failed(format!(
            "codesign entitlements check failed for {platform}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let xml = String::from_utf8_lossy(&output.stdout);
    let xml_start = xml
        .find("<?xml")
        .or_else(|| xml.find("<plist"))
        .unwrap_or(0);
    let val =
        plist::Value::from_reader_xml(Cursor::new(xml[xml_start..].as_bytes())).map_err(|e| {
            ReleaseError::Failed(format!(
                "failed to parse entitlements plist for {platform}: {e}"
            ))
        })?;
    let sandboxed = val
        .as_dictionary()
        .and_then(|d| d.get("com.apple.security.app-sandbox"))
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);
    if !sandboxed {
        return Err(ReleaseError::Failed(format!(
            "App Sandbox is off for {platform} archive ({}).",
            app_bundle.display()
        )));
    }
    Ok(())
}
