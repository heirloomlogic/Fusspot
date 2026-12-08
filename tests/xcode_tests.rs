use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use fusspot::cli::{execute, CheckXcodeArgs, Cli, Commands};
use fusspot::xcode::{
    check_archive_xcode, maybe_clear_derived_data, resolve_gm_xcode, write_derived_data_stamp,
    XcodeError, XcodeResolveOptions,
};
use tempfile::TempDir;

fn make_mock_xcode(
    root: &Path,
    app_name: &str,
    short_version: &str,
    build_version: &str,
    icon_name: &str,
    include_xcodebuild: bool,
) -> PathBuf {
    let app_dir = root.join(app_name);
    let contents_dir = app_dir.join("Contents");
    let dev_dir = contents_dir.join("Developer");

    if include_xcodebuild {
        let bin_dir = dev_dir.join("usr/bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let xb = bin_dir.join("xcodebuild");
        fs::write(&xb, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = fs::metadata(&xb).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&xb, perms).unwrap();
    } else {
        fs::create_dir_all(&contents_dir).unwrap();
    }

    let mut info_dict = plist::Dictionary::new();
    info_dict.insert(
        "CFBundleShortVersionString".into(),
        plist::Value::String(short_version.into()),
    );
    info_dict.insert(
        "CFBundleIconName".into(),
        plist::Value::String(icon_name.into()),
    );
    info_dict.insert(
        "CFBundleIconFile".into(),
        plist::Value::String(icon_name.into()),
    );
    plist::Value::Dictionary(info_dict)
        .to_file_xml(contents_dir.join("Info.plist"))
        .unwrap();

    let mut ver_dict = plist::Dictionary::new();
    ver_dict.insert(
        "CFBundleShortVersionString".into(),
        plist::Value::String(short_version.into()),
    );
    ver_dict.insert(
        "ProductBuildVersion".into(),
        plist::Value::String(build_version.into()),
    );
    plist::Value::Dictionary(ver_dict)
        .to_file_xml(contents_dir.join("version.plist"))
        .unwrap();

    dev_dir
}

#[test]
fn auto_selects_highest_version_gm_xcode_when_active_is_beta_and_ignores_manager_app() {
    let tmp = TempDir::new().unwrap();
    let beta = make_mock_xcode(
        tmp.path(),
        "Xcode-27.3.0-Beta.2.app",
        "27.3",
        "27C5035i",
        "XcodeBeta",
        true,
    );
    make_mock_xcode(
        tmp.path(),
        "Xcode-27.2.0.app",
        "27.2",
        "27B52",
        "Xcode",
        true,
    );
    let newest_gm = make_mock_xcode(
        tmp.path(),
        "Xcode-27.10.0.app",
        "27.10",
        "27J100",
        "Xcode",
        true,
    );
    make_mock_xcode(tmp.path(), "Xcodes.app", "99.0", "99Z99", "Xcode", false);

    let res = resolve_gm_xcode(&XcodeResolveOptions {
        allow_beta: false,
        search_root: tmp.path().to_path_buf(),
        active_dir: Some(beta),
        developer_dir: None,
    })
    .unwrap();

    assert_eq!(res.developer_dir, newest_gm);
    assert!(!res.is_beta);
}

#[test]
fn rejects_explicit_beta_developer_dir_by_icon_even_without_beta_in_name() {
    let tmp = TempDir::new().unwrap();
    let beta = make_mock_xcode(tmp.path(), "Xcode.app", "27.3", "27C100", "XcodeBeta", true);

    let err = resolve_gm_xcode(&XcodeResolveOptions {
        allow_beta: false,
        search_root: tmp.path().to_path_buf(),
        active_dir: None,
        developer_dir: Some(beta),
    })
    .unwrap_err();

    assert!(matches!(err, XcodeError::ExplicitBetaOrInvalid(_)));
    assert!(err.to_string().contains("Beta"));
}

#[test]
fn rejects_explicit_seed_build_developer_dir_even_with_gm_icon() {
    let tmp = TempDir::new().unwrap();
    let seed = make_mock_xcode(tmp.path(), "Xcode.app", "27.3", "27C5035i", "Xcode", true);

    let err = resolve_gm_xcode(&XcodeResolveOptions {
        allow_beta: false,
        search_root: tmp.path().to_path_buf(),
        active_dir: None,
        developer_dir: Some(seed),
    })
    .unwrap_err();

    assert!(err.to_string().contains("Beta"));
}

#[test]
fn allows_beta_when_flag_is_set_and_cli_prints_developer_dir() {
    let tmp = TempDir::new().unwrap();
    let beta = make_mock_xcode(
        tmp.path(),
        "Xcode-Beta.app",
        "27.3",
        "27C5035i",
        "XcodeBeta",
        true,
    );

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute(
        Cli {
            config: None,
            command: Commands::CheckXcode(CheckXcodeArgs {
                allow_beta_xcode: true,
                search_root: Some(tmp.path().to_path_buf()),
                active_dir: None,
                developer_dir: Some(beta.clone()),
            }),
        },
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    assert_eq!(
        String::from_utf8(out).unwrap().trim(),
        beta.to_string_lossy()
    );
    assert!(String::from_utf8(err)
        .unwrap()
        .contains("ALLOW_BETA_XCODE=1"));
}

#[test]
fn fails_when_active_is_beta_and_no_gm_exists() {
    let tmp = TempDir::new().unwrap();
    let beta = make_mock_xcode(
        tmp.path(),
        "Xcode-Beta.app",
        "27.3",
        "27C5035i",
        "XcodeBeta",
        true,
    );

    let err = resolve_gm_xcode(&XcodeResolveOptions {
        allow_beta: false,
        search_root: tmp.path().to_path_buf(),
        active_dir: Some(beta),
        developer_dir: None,
    })
    .unwrap_err();

    assert!(matches!(err, XcodeError::NoGmXcodeFound { .. }));
}

#[test]
fn check_archive_xcode_rejects_seed_build_and_accepts_gm() {
    let tmp = TempDir::new().unwrap();

    let mac_archive = tmp.path().join("mac.xcarchive");
    let mac_contents = mac_archive.join("Products/Applications/App.app/Contents");
    fs::create_dir_all(&mac_contents).unwrap();
    let mut d = plist::Dictionary::new();
    d.insert(
        "DTXcodeBuild".into(),
        plist::Value::String("27C5035i".into()),
    );
    plist::Value::Dictionary(d)
        .to_file_xml(mac_contents.join("Info.plist"))
        .unwrap();

    let err = check_archive_xcode("mac", &mac_archive, false).unwrap_err();
    assert!(matches!(err, XcodeError::BetaArchiveDetected { .. }));
    assert!(check_archive_xcode("mac", &mac_archive, true).is_ok());

    let ios_archive = tmp.path().join("ios.xcarchive");
    let ios_app = ios_archive.join("Products/Applications/App.app");
    fs::create_dir_all(&ios_app).unwrap();
    let mut d2 = plist::Dictionary::new();
    d2.insert("DTXcodeBuild".into(), plist::Value::String("27B52".into()));
    plist::Value::Dictionary(d2)
        .to_file_xml(ios_app.join("Info.plist"))
        .unwrap();

    assert!(check_archive_xcode("ios", &ios_archive, false).is_ok());
}

#[test]
fn derived_data_stamp_clears_on_mismatch_and_preserves_on_match() {
    let tmp = TempDir::new().unwrap();
    let dd = tmp.path().join("DerivedData");
    let stamp = tmp.path().join(".derived-data-xcode-build");

    fs::create_dir_all(&dd).unwrap();
    fs::write(dd.join("marker.txt"), "stale").unwrap();
    write_derived_data_stamp(&stamp, Some("27A100")).unwrap();

    // Matching build keeps DerivedData intact
    assert!(!maybe_clear_derived_data(&dd, &stamp, Some("27A100")).unwrap());
    assert!(dd.join("marker.txt").exists());

    // Changed build clears DerivedData
    assert!(maybe_clear_derived_data(&dd, &stamp, Some("27B52")).unwrap());
    assert!(!dd.exists());
}
