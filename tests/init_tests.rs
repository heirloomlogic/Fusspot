use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fusspot::config::{load_config, read_marketing_version, VersionSource};
use fusspot::init::{init_repo, InitOptions};
use fusspot::metadata::parser::normalize_platforms;
use tempfile::TempDir;

fn run_fuss_cmd(cwd: &Path, args: &[&str], dry_run_env: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fuss"));
    cmd.current_dir(cwd).args(args).env_remove("TEST_TIMEOUT");
    match dry_run_env {
        Some(v) => {
            cmd.env("DRY_RUN", v);
        }
        None => {
            cmd.env_remove("DRY_RUN");
        }
    }
    cmd.output().unwrap()
}

#[test]
fn init_bootstraps_empty_directory_with_10_minute_default_timeout() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("Fresh App");
    fs::create_dir_all(&repo).unwrap();

    let out = run_fuss_cmd(&repo, &["init"], None);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Created"), "stdout: {stdout}");
    assert!(stdout.contains("600s"), "stdout: {stdout}");
    assert!(stdout.contains("placeholder"), "stdout: {stdout}");

    let cfg_path = repo.join("fusspot.toml");
    assert!(cfg_path.is_file());
    let raw = fs::read_to_string(&cfg_path).unwrap();
    assert!(raw.contains("test_timeout = 600"), "raw:\n{raw}");
    assert!(
        raw.contains("derived_data = \".context/DerivedData\""),
        "raw:\n{raw}"
    );

    let loaded = load_config(&cfg_path).unwrap();
    let app = loaded.require_app().unwrap();
    assert_eq!(app.bundle_id, "com.example.freshapp");
    assert_eq!(app.team_id, "YOUR_TEAM_ID");
    assert_eq!(app.project, PathBuf::from("Fresh App.xcodeproj"));
    assert_eq!(loaded.config.run.test_timeout, 600);
    assert_eq!(
        loaded.config.platforms["mac"].scheme.as_deref(),
        Some("Fresh App")
    );
    assert_eq!(loaded.config.platforms["mac"].verify_sandbox, Some(true));
    assert_eq!(
        loaded.config.platforms["mac"].verify_hardened_runtime,
        Some(true)
    );
    assert_eq!(
        loaded.config.platforms["ios"].scheme.as_deref(),
        Some("Fresh App")
    );
}

#[test]
fn init_detects_xcodeproj_schemes_catalog_and_store_docs() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();

    let xcodeproj = repo.join("Gibbous.xcodeproj");
    let schemes_dir = xcodeproj.join("xcshareddata/xcschemes");
    fs::create_dir_all(&schemes_dir).unwrap();
    fs::write(schemes_dir.join("Gibbous.xcscheme"), "<Scheme/>").unwrap();
    fs::write(schemes_dir.join("GibbousMac.xcscheme"), "<Scheme/>").unwrap();
    fs::write(schemes_dir.join("GibbousTests.xcscheme"), "<Scheme/>").unwrap();

    fs::write(
        xcodeproj.join("project.pbxproj"),
        r#"
// !$*UTF8*$!
{
	objects = {
		001 = {
			buildSettings = {
				DEVELOPMENT_TEAM = K23JVP3VA8;
				IPHONEOS_DEPLOYMENT_TARGET = 18.6.1;
				PRODUCT_BUNDLE_IDENTIFIER = com.heirloomlogic.Gibbous;
				SUPPORTED_PLATFORMS = "iphoneos iphonesimulator macosx";
			};
		};
		002 = {
			buildSettings = {
				PRODUCT_BUNDLE_IDENTIFIER = com.heirloomlogic.Gibbous.GibbousWidgetExtension;
			};
		};
		003 = {
			buildSettings = {
				PRODUCT_BUNDLE_IDENTIFIER = com.heirloomlogic.GibbousTests;
			};
		};
	};
}
"#,
    )
    .unwrap();

    fs::create_dir_all(repo.join("GibbousCore/Resources")).unwrap();
    fs::write(
        repo.join("GibbousCore/Resources/Localizable.xcstrings"),
        "{}",
    )
    .unwrap();
    fs::create_dir_all(repo.join("Docs")).unwrap();
    fs::write(repo.join("Docs/STORE-LISTING.md"), "# Gibbous").unwrap();
    fs::write(repo.join("Docs/SUBMISSION.md"), "# Submission").unwrap();

    let out = run_fuss_cmd(repo, &["init"], None);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let loaded = load_config(&repo.join("fusspot.toml")).unwrap();
    let app = loaded.require_app().unwrap();
    assert_eq!(app.bundle_id, "com.heirloomlogic.Gibbous");
    assert_eq!(app.team_id, "K23JVP3VA8");
    assert_eq!(app.project, PathBuf::from("Gibbous.xcodeproj"));
    assert_eq!(loaded.config.run.test_timeout, 600);
    assert_eq!(
        loaded.config.platforms["mac"].scheme.as_deref(),
        Some("GibbousMac")
    );
    assert_eq!(
        loaded.config.platforms["ios"].scheme.as_deref(),
        Some("Gibbous")
    );
    assert_eq!(
        loaded.config.platforms["ios"].min_runtime.as_deref(),
        Some("18.6")
    );
    assert_eq!(
        loaded.config.checks.string_catalog,
        Some(PathBuf::from("GibbousCore/Resources/Localizable.xcstrings"))
    );
    assert_eq!(
        loaded.config.store.listing,
        Some(PathBuf::from("Docs/STORE-LISTING.md"))
    );
    assert_eq!(
        loaded.config.store.submission,
        Some(PathBuf::from("Docs/SUBMISSION.md"))
    );
    assert_eq!(loaded.config.store.platforms, vec!["mac", "ios"]);
}

#[test]
fn init_detects_xcodegen_project_and_skips_test_targets() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::create_dir_all(repo.join("Apple")).unwrap();
    fs::write(
        repo.join("Apple/project.yml"),
        r#"
name: Kitaka
options:
  bundleIdPrefix: com.heirloomlogic
settings:
  base:
    MARKETING_VERSION: "1.3.0"
    DEVELOPMENT_TEAM: K23JVP3VA8
targets:
  Kitaka:
    type: application
    platform: iOS
    deploymentTarget: "18.6"
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: com.heirloomlogic.kitaka
  KitakaMac:
    type: application
    platform: macOS
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: com.heirloomlogic.kitaka
        PRODUCT_NAME: Kitaka
  KitakaTV:
    type: application
    platform: tvOS
    deploymentTarget: "18.0"
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: com.heirloomlogic.kitaka.tv
  KitakaTests:
    type: bundle.unit-test
    platform: iOS
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: com.heirloomlogic.kitaka.tests
"#,
    )
    .unwrap();

    let out = run_fuss_cmd(repo, &["init"], None);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let loaded = load_config(&repo.join("fusspot.toml")).unwrap();
    let app = loaded.require_app().unwrap();
    assert_eq!(app.bundle_id, "com.heirloomlogic.kitaka");
    assert_eq!(app.team_id, "K23JVP3VA8");
    assert_eq!(app.project, PathBuf::from("Apple/Kitaka.xcodeproj"));
    assert_eq!(
        app.version_source,
        Some(VersionSource::Xcodegen(PathBuf::from("Apple/project.yml")))
    );
    assert_eq!(
        app.pre_build,
        vec!["xcodegen generate --spec Apple/project.yml"]
    );
    assert_eq!(
        read_marketing_version(&loaded.repo_root, app).unwrap(),
        "1.3.0"
    );
    assert_eq!(loaded.config.run.test_timeout, 600);
    assert_eq!(
        loaded.config.platforms["mac"].scheme.as_deref(),
        Some("KitakaMac")
    );
    assert_eq!(
        loaded.config.platforms["mac"].product_name.as_deref(),
        Some("Kitaka")
    );
    assert_eq!(
        loaded.config.platforms["ios"].scheme.as_deref(),
        Some("Kitaka")
    );
    assert_eq!(
        loaded.config.platforms["ios"].min_runtime.as_deref(),
        Some("18.6")
    );
    assert_eq!(
        loaded.config.platforms["tv"].scheme.as_deref(),
        Some("KitakaTV")
    );
    assert_eq!(
        loaded.config.platforms["tv"].min_runtime.as_deref(),
        Some("18.0")
    );
    assert!(!loaded.config.platforms.contains_key("watch"));
}

#[test]
fn init_excludes_watch_from_store_platforms() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::create_dir_all(repo.join("Docs")).unwrap();
    fs::write(repo.join("Docs/STORE-LISTING.md"), "# App").unwrap();

    let res = init_repo(&InitOptions {
        repo_dir: repo.to_path_buf(),
        output_path: repo.join("fusspot.toml"),
        bundle_id: Some("com.heirloomlogic.pulse".to_string()),
        team_id: Some("K23JVP3VA8".to_string()),
        asc_app_id: None,
        project: Some(PathBuf::from("Pulse.xcodeproj")),
        scheme: Some("Pulse".to_string()),
        platforms: vec!["ios".to_string(), "watch".to_string()],
        test_timeout: None,
        force: false,
        dry_run: false,
    })
    .unwrap();

    let loaded = load_config(&res.output_path).unwrap();
    assert!(loaded.config.platforms.contains_key("ios"));
    assert!(loaded.config.platforms.contains_key("watch"));
    assert_eq!(loaded.config.store.platforms, vec!["ios"]);
    assert!(normalize_platforms(&loaded.config.store.platforms, None).is_ok());
}

#[test]
fn init_refuses_overwrite_without_force_and_supports_dry_run() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();

    // --dry-run prints valid TOML without creating fusspot.toml
    let dry = run_fuss_cmd(repo, &["init", "--dry-run"], None);
    assert!(dry.status.success());
    assert!(!repo.join("fusspot.toml").exists());
    let dry_toml = String::from_utf8(dry.stdout).unwrap();
    assert!(dry_toml.contains("test_timeout = 600"));

    // DRY_RUN=1 also avoids writing
    let dry_env = run_fuss_cmd(repo, &["init"], Some("1"));
    assert!(dry_env.status.success());
    assert!(!repo.join("fusspot.toml").exists());

    // Initial write succeeds
    let first = run_fuss_cmd(repo, &["init"], None);
    assert!(first.status.success());
    assert!(repo.join("fusspot.toml").is_file());

    // Second write without --force fails with exit 1
    let conflict = run_fuss_cmd(repo, &["init"], None);
    assert_eq!(conflict.status.code(), Some(1));
    let err_str = String::from_utf8_lossy(&conflict.stderr);
    assert!(err_str.contains("--force"), "stderr: {err_str}");

    // --force overwrites and updates output
    let forced = run_fuss_cmd(repo, &["init", "--force", "--test-timeout", "900"], None);
    assert!(forced.status.success());
    let out_str = String::from_utf8_lossy(&forced.stdout);
    assert!(out_str.contains("Updated"), "stdout: {out_str}");
    let loaded = load_config(&repo.join("fusspot.toml")).unwrap();
    assert_eq!(loaded.config.run.test_timeout, 900);
}

#[test]
fn init_supports_cli_overrides_custom_config_path_and_end_to_end_test_dry_run() {
    let tmp = TempDir::new().unwrap();
    let target_repo = tmp.path().join("TargetApp");
    fs::create_dir_all(&target_repo).unwrap();

    // Invalid platform exits with code 2
    let bad = run_fuss_cmd(&target_repo, &["init", "--platform", "android"], None);
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown platform"));

    // Explicit overrides + positional dir + custom --config path
    let custom_cfg = tmp.path().join("custom/fusspot.toml");
    let ok = run_fuss_cmd(
        tmp.path(),
        &[
            "--config",
            custom_cfg.to_str().unwrap(),
            "init",
            target_repo.to_str().unwrap(),
            "--bundle-id",
            "com.heirloomlogic.demo",
            "--team-id",
            "TEAM123456",
            "--asc-app-id",
            "9876543210",
            "--project",
            "Apple/Demo.xcodeproj",
            "--scheme",
            "DemoScheme",
            "--platforms",
            "mac,tv",
            "--test-timeout",
            "300",
        ],
        None,
    );
    assert!(
        ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let loaded = load_config(&custom_cfg).unwrap();
    let app = loaded.require_app().unwrap();
    assert_eq!(app.bundle_id, "com.heirloomlogic.demo");
    assert_eq!(app.team_id, "TEAM123456");
    assert_eq!(app.asc_app_id.as_deref(), Some("9876543210"));
    assert_eq!(app.project, PathBuf::from("Apple/Demo.xcodeproj"));
    assert_eq!(loaded.config.run.test_timeout, 300);
    assert_eq!(
        loaded.config.platforms["mac"].scheme.as_deref(),
        Some("DemoScheme")
    );
    assert_eq!(
        loaded.config.platforms["tv"].scheme.as_deref(),
        Some("DemoScheme")
    );
    assert!(!loaded.config.platforms.contains_key("ios"));

    // End-to-end: `fuss init` followed immediately by `fuss test mac --dry-run` shows timeout=600s
    let fresh_dir = tmp.path().join("E2E");
    fs::create_dir_all(&fresh_dir).unwrap();
    let init_out = run_fuss_cmd(&fresh_dir, &["init"], None);
    assert!(init_out.status.success());

    let test_out = run_fuss_cmd(&fresh_dir, &["test", "mac", "--dry-run"], None);
    assert!(
        test_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&test_out.stderr)
    );
    let test_stdout = String::from_utf8_lossy(&test_out.stdout);
    assert!(
        test_stdout.contains("timeout=600s"),
        "stdout: {test_stdout}"
    );
}
