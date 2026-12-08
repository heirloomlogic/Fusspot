use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::Command;

use fusspot::update::{
    compare_versions, extract_tag_from_release_url, normalize_release_tag, parse_sha256sums,
    run_update, sha256_hex, ReleaseTransport, UpdateError, UpdateOptions, UpdateOutcome,
};
use tempfile::TempDir;

struct MockReleaseTransport {
    latest_tag: Result<String, String>,
    files: HashMap<String, Vec<u8>>,
    resolved_count: RefCell<usize>,
    downloads: RefCell<Vec<String>>,
}

impl MockReleaseTransport {
    fn new(latest_tag: &str) -> Self {
        Self {
            latest_tag: Ok(latest_tag.to_string()),
            files: HashMap::new(),
            resolved_count: RefCell::new(0),
            downloads: RefCell::new(Vec::new()),
        }
    }
}

impl ReleaseTransport for MockReleaseTransport {
    fn resolve_latest_tag(&self, _repo: &str) -> Result<String, UpdateError> {
        *self.resolved_count.borrow_mut() += 1;
        self.latest_tag.clone().map_err(UpdateError::Http)
    }

    fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
        self.downloads.borrow_mut().push(url.to_string());
        self.files
            .get(url)
            .cloned()
            .ok_or_else(|| UpdateError::Http(format!("GET {url} returned HTTP 404")))
    }
}

fn build_release_tarball(tag: &str, target: &str, binary_bytes: &[u8]) -> Vec<u8> {
    let tmp = TempDir::new().unwrap();
    let dir_name = format!("fusspot-{tag}-{target}");
    let stage = tmp.path().join(&dir_name);
    fs::create_dir_all(&stage).unwrap();

    let bin_path = stage.join("fuss");
    fs::write(&bin_path, binary_bytes).unwrap();
    fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("fuss", stage.join("fusspot")).unwrap();
    fs::write(stage.join("README.md"), "Fusspot").unwrap();

    let archive_name = format!("{dir_name}.tar.gz");
    let archive_path = tmp.path().join(&archive_name);
    let status = Command::new("tar")
        .arg("-C")
        .arg(tmp.path())
        .arg("-czf")
        .arg(&archive_path)
        .arg(&dir_name)
        .status()
        .unwrap();
    assert!(status.success(), "tar -czf failed");
    fs::read(&archive_path).unwrap()
}

fn setup_release_assets(
    transport: &mut MockReleaseTransport,
    tag: &str,
    target: &str,
    binary_bytes: &[u8],
) -> (String, String) {
    let archive_name = format!("fusspot-{tag}-{target}.tar.gz");
    let archive_bytes = build_release_tarball(tag, target, binary_bytes);
    let archive_sha = sha256_hex(&archive_bytes);
    let sums_text = format!("{archive_sha}  {archive_name}\n");

    let base_url = format!("https://github.com/heirloomlogic/Fusspot/releases/download/{tag}");
    let archive_url = format!("{base_url}/{archive_name}");
    let sums_url = format!("{base_url}/SHA256SUMS.txt");
    transport.files.insert(archive_url.clone(), archive_bytes);
    transport
        .files
        .insert(sums_url.clone(), sums_text.into_bytes());
    (archive_url, sums_url)
}

#[test]
fn pure_helpers_parse_tags_versions_and_checksums() {
    assert_eq!(
        extract_tag_from_release_url(
            "https://github.com/heirloomlogic/Fusspot/releases/tag/v0.1.0"
        ),
        Some("v0.1.0".to_string())
    );
    assert_eq!(
        extract_tag_from_release_url(
            "https://github.com/heirloomlogic/Fusspot/releases/tag/v0.2.0/?foo=bar#top"
        ),
        Some("v0.2.0".to_string())
    );
    assert_eq!(
        extract_tag_from_release_url("https://github.com/heirloomlogic/Fusspot/releases/latest"),
        None
    );
    assert_eq!(
        extract_tag_from_release_url(
            "https://github.com/heirloomlogic/Fusspot/releases/tag/v0.1.0/extra"
        ),
        None
    );

    assert_eq!(normalize_release_tag("0.2.0").unwrap(), "v0.2.0");
    assert_eq!(normalize_release_tag("v0.2.0").unwrap(), "v0.2.0");
    assert_eq!(normalize_release_tag("V0.2.0-rc.1").unwrap(), "v0.2.0-rc.1");
    for invalid in ["", "   ", "v", "../bad", "v0.1.0/extra", "v0.1.0?x=1"] {
        assert!(
            matches!(
                normalize_release_tag(invalid),
                Err(UpdateError::InvalidVersion(_))
            ),
            "expected InvalidVersion for {invalid:?}"
        );
    }

    assert_eq!(compare_versions("0.1.0", "v0.1.0"), Some(Ordering::Equal));
    assert_eq!(compare_versions("0.1.0", "v0.2.0"), Some(Ordering::Less));
    assert_eq!(compare_versions("0.2.0", "v0.10.0"), Some(Ordering::Less));
    assert_eq!(compare_versions("0.3.0", "v0.2.0"), Some(Ordering::Greater));
    assert_eq!(
        compare_versions("0.2.0-rc.2", "v0.2.0-rc.10"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_versions("0.2.0-rc.1", "v0.2.0"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_versions("0.2.0+build.5", "v0.2.0"),
        Some(Ordering::Equal)
    );

    let sums = format!(
        "# comment\n{}  fusspot-v0.2.0-aarch64-apple-darwin.tar.gz\n{} *./fusspot-v0.2.0-x86_64-unknown-linux-gnu.tar.gz\nbadhash  broken.tar.gz\n",
        "a".repeat(64),
        "B".repeat(64)
    );
    assert_eq!(
        parse_sha256sums(&sums, "fusspot-v0.2.0-aarch64-apple-darwin.tar.gz"),
        Some("a".repeat(64))
    );
    assert_eq!(
        parse_sha256sums(&sums, "fusspot-v0.2.0-x86_64-unknown-linux-gnu.tar.gz"),
        Some("b".repeat(64))
    );
    assert_eq!(parse_sha256sums(&sums, "broken.tar.gz"), None);
    assert_eq!(parse_sha256sums(&sums, "missing.tar.gz"), None);
}

#[test]
fn up_to_date_and_newer_versions_skip_downloads() {
    let transport = MockReleaseTransport::new("v0.2.0");

    let up_to_date = run_update(
        &UpdateOptions {
            current_version: "0.2.0".to_string(),
            target_override: Some("aarch64-apple-darwin".to_string()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    assert_eq!(
        up_to_date,
        UpdateOutcome::UpToDate {
            current: "0.2.0".to_string(),
            latest: "v0.2.0".to_string()
        }
    );
    assert!(transport.downloads.borrow().is_empty());

    let newer = run_update(
        &UpdateOptions {
            current_version: "0.3.0".to_string(),
            target_override: Some("aarch64-apple-darwin".to_string()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    assert_eq!(
        newer,
        UpdateOutcome::NewerThanLatest {
            current: "0.3.0".to_string(),
            latest: "v0.2.0".to_string()
        }
    );
    assert!(transport.downloads.borrow().is_empty());
}

#[test]
fn check_and_dry_run_do_not_download_or_modify_binary() {
    let tmp = TempDir::new().unwrap();
    let bin = tmp.path().join("fuss");
    let orig = b"#!/bin/sh\necho old\n";
    fs::write(&bin, orig).unwrap();

    let transport = MockReleaseTransport::new("v0.2.0");

    let checked = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            check: true,
            target_override: Some("aarch64-apple-darwin".to_string()),
            install_path_override: Some(bin.clone()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    assert_eq!(
        checked,
        UpdateOutcome::UpdateAvailable {
            current: "0.1.0".to_string(),
            target: "v0.2.0".to_string(),
            target_triple: Some("aarch64-apple-darwin".to_string()),
        }
    );
    assert!(transport.downloads.borrow().is_empty());

    let checked_unsupported = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            check: true,
            target_override: Some(String::new()),
            install_path_override: Some(bin.clone()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    assert_eq!(
        checked_unsupported,
        UpdateOutcome::UpdateAvailable {
            current: "0.1.0".to_string(),
            target: "v0.2.0".to_string(),
            target_triple: None,
        }
    );

    let dry = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            dry_run: true,
            target_override: Some("aarch64-apple-darwin".to_string()),
            install_path_override: Some(bin.clone()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    match dry {
        UpdateOutcome::DryRun {
            current,
            target,
            target_triple,
            install_path,
            archive_url,
        } => {
            assert_eq!(current, "0.1.0");
            assert_eq!(target, "v0.2.0");
            assert_eq!(target_triple, "aarch64-apple-darwin");
            assert_eq!(install_path, fs::canonicalize(&bin).unwrap());
            assert_eq!(
                archive_url,
                "https://github.com/heirloomlogic/Fusspot/releases/download/v0.2.0/fusspot-v0.2.0-aarch64-apple-darwin.tar.gz"
            );
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert!(transport.downloads.borrow().is_empty());
    assert_eq!(fs::read(&bin).unwrap(), orig);
}

#[test]
fn update_replaces_standalone_cargo_sibling_and_symlink_layouts() {
    let new_bytes = b"#!/bin/sh\necho fusspot-0.2.0\n";
    let mut transport = MockReleaseTransport::new("v0.2.0");
    setup_release_assets(&mut transport, "v0.2.0", "aarch64-apple-darwin", new_bytes);

    // 1. Standalone `fuss` (does not create `fusspot`)
    let tmp1 = TempDir::new().unwrap();
    let fuss1 = tmp1.path().join("fuss");
    fs::write(&fuss1, b"old").unwrap();
    let out1 = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            target_override: Some("aarch64-apple-darwin".to_string()),
            install_path_override: Some(fuss1.clone()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    match out1 {
        UpdateOutcome::Updated {
            previous,
            version,
            installed_paths,
        } => {
            assert_eq!(previous, "0.1.0");
            assert_eq!(version, "v0.2.0");
            assert_eq!(installed_paths, vec![fs::canonicalize(&fuss1).unwrap()]);
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert_eq!(fs::read(&fuss1).unwrap(), new_bytes);
    assert_eq!(
        fs::metadata(&fuss1).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(!tmp1.path().join("fusspot").exists());

    // 2. Cargo-style regular sibling files (`fuss` + regular `fusspot`)
    let tmp2 = TempDir::new().unwrap();
    let fuss2 = tmp2.path().join("fuss");
    let fusspot2 = tmp2.path().join("fusspot");
    fs::write(&fuss2, b"old-fuss").unwrap();
    fs::write(&fusspot2, b"old-fusspot").unwrap();
    let out2 = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            target_override: Some("aarch64-apple-darwin".to_string()),
            install_path_override: Some(fuss2.clone()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    match out2 {
        UpdateOutcome::Updated {
            installed_paths, ..
        } => {
            assert_eq!(
                installed_paths,
                vec![
                    fs::canonicalize(&fuss2).unwrap(),
                    fs::canonicalize(&fusspot2).unwrap(),
                ]
            );
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert_eq!(fs::read(&fuss2).unwrap(), new_bytes);
    assert_eq!(fs::read(&fusspot2).unwrap(), new_bytes);
    assert!(!fs::symlink_metadata(&fusspot2)
        .unwrap()
        .file_type()
        .is_symlink());

    // 3. Tarball-style symlink (`fuss` + symlink `fusspot -> fuss`), even when invoked via `fusspot`
    let tmp3 = TempDir::new().unwrap();
    let fuss3 = tmp3.path().join("fuss");
    let fusspot3 = tmp3.path().join("fusspot");
    fs::write(&fuss3, b"old-fuss").unwrap();
    symlink("fuss", &fusspot3).unwrap();
    let out3 = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            target_override: Some("aarch64-apple-darwin".to_string()),
            install_path_override: Some(fusspot3.clone()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    match out3 {
        UpdateOutcome::Updated {
            installed_paths, ..
        } => {
            assert_eq!(installed_paths, vec![fs::canonicalize(&fuss3).unwrap()]);
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert_eq!(fs::read(&fuss3).unwrap(), new_bytes);
    assert!(fs::symlink_metadata(&fusspot3)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read(&fusspot3).unwrap(), new_bytes);
}

#[test]
fn update_aborts_on_checksum_mismatch_or_missing_checksum_and_supports_version_and_force() {
    let tmp = TempDir::new().unwrap();
    let bin = tmp.path().join("fuss");
    let orig = b"#!/bin/sh\necho original\n";
    fs::write(&bin, orig).unwrap();

    // 1. Checksum mismatch leaves original binary untouched
    let mut bad_sha_transport = MockReleaseTransport::new("v0.2.0");
    let (_, sums_url) = setup_release_assets(
        &mut bad_sha_transport,
        "v0.2.0",
        "x86_64-unknown-linux-gnu",
        b"new-bin",
    );
    bad_sha_transport.files.insert(
        sums_url,
        format!(
            "{}  fusspot-v0.2.0-x86_64-unknown-linux-gnu.tar.gz\n",
            "0".repeat(64)
        )
        .into_bytes(),
    );
    let mismatch = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            target_override: Some("x86_64-unknown-linux-gnu".to_string()),
            install_path_override: Some(bin.clone()),
            ..Default::default()
        },
        &bad_sha_transport,
    )
    .unwrap_err();
    assert!(matches!(mismatch, UpdateError::ChecksumMismatch { .. }));
    assert_eq!(fs::read(&bin).unwrap(), orig);

    // 2. Missing checksum entry leaves original binary untouched
    let mut missing_sha_transport = MockReleaseTransport::new("v0.2.0");
    let (_, sums_url2) = setup_release_assets(
        &mut missing_sha_transport,
        "v0.2.0",
        "x86_64-unknown-linux-gnu",
        b"new-bin",
    );
    missing_sha_transport.files.insert(
        sums_url2,
        format!("{}  other-file.tar.gz\n", "a".repeat(64)).into_bytes(),
    );
    let missing = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            target_override: Some("x86_64-unknown-linux-gnu".to_string()),
            install_path_override: Some(bin.clone()),
            ..Default::default()
        },
        &missing_sha_transport,
    )
    .unwrap_err();
    assert!(matches!(missing, UpdateError::MissingChecksum { .. }));
    assert_eq!(fs::read(&bin).unwrap(), orig);

    // 3. Explicit --version v0.1.0 downgrades from 0.2.0 without resolving latest
    let v010_bytes = b"#!/bin/sh\necho v0.1.0\n";
    let mut transport = MockReleaseTransport::new("v0.9.0");
    setup_release_assets(&mut transport, "v0.1.0", "aarch64-apple-darwin", v010_bytes);

    let downgrade = run_update(
        &UpdateOptions {
            current_version: "0.2.0".to_string(),
            version: Some("v0.1.0".to_string()),
            target_override: Some("aarch64-apple-darwin".to_string()),
            install_path_override: Some(bin.clone()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    assert!(matches!(
        downgrade,
        UpdateOutcome::Updated { version, .. } if version == "v0.1.0"
    ));
    assert_eq!(*transport.resolved_count.borrow(), 0);
    assert_eq!(fs::read(&bin).unwrap(), v010_bytes);

    // 4. --force reinstalls same version
    let forced_bytes = b"#!/bin/sh\necho forced-v0.1.0\n";
    setup_release_assets(
        &mut transport,
        "v0.1.0",
        "aarch64-apple-darwin",
        forced_bytes,
    );
    let forced = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            version: Some("0.1.0".to_string()),
            force: true,
            target_override: Some("aarch64-apple-darwin".to_string()),
            install_path_override: Some(bin.clone()),
            ..Default::default()
        },
        &transport,
    )
    .unwrap();
    assert!(matches!(
        forced,
        UpdateOutcome::Updated { version, .. } if version == "v0.1.0"
    ));
    assert_eq!(fs::read(&bin).unwrap(), forced_bytes);

    // 5. Unsupported target returns actionable cargo install error
    let unsupported = run_update(
        &UpdateOptions {
            current_version: "0.1.0".to_string(),
            version: Some("v0.2.0".to_string()),
            target_override: Some(String::new()),
            install_path_override: Some(PathBuf::from("/tmp/fuss")),
            ..Default::default()
        },
        &transport,
    )
    .unwrap_err();
    assert!(matches!(unsupported, UpdateError::UnsupportedTarget { .. }));
    assert!(unsupported.to_string().contains("cargo install"));
}

#[test]
fn cli_update_help_and_invalid_version_exit_codes() {
    let help = Command::new(env!("CARGO_BIN_EXE_fuss"))
        .args(["update", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("--check"), "stdout: {help_out}");
    assert!(help_out.contains("--version"), "stdout: {help_out}");
    assert!(help_out.contains("--force"), "stdout: {help_out}");
    assert!(help_out.contains("--dry-run"), "stdout: {help_out}");

    let bad_ver = Command::new(env!("CARGO_BIN_EXE_fuss"))
        .args(["update", "--version", "../bad"])
        .output()
        .unwrap();
    assert_eq!(bad_ver.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&bad_ver.stderr);
    assert!(stderr.contains("invalid version"), "stderr: {stderr}");
}
