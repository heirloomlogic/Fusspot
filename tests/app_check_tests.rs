use std::fs;
use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use fusspot::app_check::{
    check_app, confirm_hard_warning, sanitize_swift, AppCheckError, AppCheckOptions,
    AppCheckReport, CheckFinding, CheckStatus, EvidenceMatch,
};
use fusspot::archive::gate_release_app_checks;
use fusspot::config::{discover_config_from, load_config, ChecksConfig};
use tempfile::TempDir;

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn make_mock_gm_xcode(root: &Path) -> PathBuf {
    let contents_dir = root.join("Xcode.app/Contents");
    let dev_dir = contents_dir.join("Developer");
    let bin_dir = dev_dir.join("usr/bin");
    fs::create_dir_all(&bin_dir).unwrap();

    let xb = bin_dir.join("xcodebuild");
    fs::write(&xb, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&xb).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&xb, perms).unwrap();

    let mut info_dict = plist::Dictionary::new();
    info_dict.insert(
        "CFBundleShortVersionString".into(),
        plist::Value::String("27.2".into()),
    );
    info_dict.insert(
        "CFBundleIconName".into(),
        plist::Value::String("Xcode".into()),
    );
    info_dict.insert(
        "CFBundleIconFile".into(),
        plist::Value::String("Xcode".into()),
    );
    plist::Value::Dictionary(info_dict)
        .to_file_xml(contents_dir.join("Info.plist"))
        .unwrap();

    let mut ver_dict = plist::Dictionary::new();
    ver_dict.insert(
        "CFBundleShortVersionString".into(),
        plist::Value::String("27.2".into()),
    );
    ver_dict.insert(
        "ProductBuildVersion".into(),
        plist::Value::String("27B52".into()),
    );
    plist::Value::Dictionary(ver_dict)
        .to_file_xml(contents_dir.join("version.plist"))
        .unwrap();

    dev_dir
}

fn run_fuss(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fuss"))
        .current_dir(cwd)
        .args(args)
        .env_remove("PLATFORMS")
        .env_remove("ALLOW_APP_WARNINGS")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn find_status<'a>(report: &'a AppCheckReport, name: &str) -> &'a CheckStatus {
    &report
        .findings
        .iter()
        .find(|f| f.name == name)
        .expect("missing finding")
        .status
}

#[test]
fn checks_config_defaults_on_when_omitted_or_partial_and_supports_waivers() {
    assert_eq!(
        ChecksConfig::default(),
        ChecksConfig {
            string_catalog: None,
            pbxproj: None,
            review_prompt: true,
            redeem_code: true,
            app_source_dirs: Vec::new(),
            review_prompt_patterns: Vec::new(),
            redeem_code_patterns: Vec::new(),
        }
    );

    let tmp = TempDir::new().unwrap();
    let cfg_omitted = tmp.path().join("omitted.toml");
    fs::write(
        &cfg_omitted,
        "[app]\nbundle_id = \"com.example.a\"\nteam_id = \"T\"\nproject = \"A.xcodeproj\"\n",
    )
    .unwrap();
    let loaded_omitted = load_config(&cfg_omitted).unwrap();
    assert!(loaded_omitted.config.checks.review_prompt);
    assert!(loaded_omitted.config.checks.redeem_code);

    let cfg_partial = tmp.path().join("partial.toml");
    fs::write(
        &cfg_partial,
        "[checks]\nstring_catalog = \"Resources/Localizable.xcstrings\"\n",
    )
    .unwrap();
    let loaded_partial = load_config(&cfg_partial).unwrap();
    assert!(loaded_partial.config.checks.review_prompt);
    assert!(loaded_partial.config.checks.redeem_code);

    let cfg_custom = tmp.path().join("custom.toml");
    fs::write(
        &cfg_custom,
        r#"
[checks]
review_prompt = false
redeem_code = true
app_source_dirs = ["Sources", "AppCore/Sources"]
review_prompt_patterns = ["ReviewManager.prompt()"]
redeem_code_patterns = ["RedeemSheetModifier", "openRedeemFlow"]
"#,
    )
    .unwrap();
    let loaded_custom = load_config(&cfg_custom).unwrap();
    assert!(!loaded_custom.config.checks.review_prompt);
    assert!(loaded_custom.config.checks.redeem_code);
    assert_eq!(
        loaded_custom.config.checks.app_source_dirs,
        vec![PathBuf::from("Sources"), PathBuf::from("AppCore/Sources")]
    );
    assert_eq!(
        loaded_custom.config.checks.review_prompt_patterns,
        vec!["ReviewManager.prompt()"]
    );
    assert_eq!(
        loaded_custom.config.checks.redeem_code_patterns,
        vec!["RedeemSheetModifier", "openRedeemFlow"]
    );

    let nested = tmp.path().join("repo/Sub/Folder");
    fs::create_dir_all(&nested).unwrap();
    write_file(
        &tmp.path().join("repo/fusspot.toml"),
        "[checks]\nredeem_code = false\n",
    );
    let discovered = discover_config_from(&nested).unwrap().unwrap();
    assert_eq!(
        fs::canonicalize(&discovered.repo_root).unwrap(),
        fs::canonicalize(tmp.path().join("repo")).unwrap()
    );
    assert!(!discovered.config.checks.redeem_code);
}

#[test]
fn sanitize_swift_strips_comments_preserves_urls_raw_multiline_interpolations_and_lines() {
    let src = [
        "// @Environment(\\.requestReview)",
        "/* outer /* nested AppStore.requestReview */ still comment",
        "   .offerCodeRedemption(isPresented: $show) */",
        "let doc = \"Call AppStore.requestReview(in: scene)\"",
        "let url = \"https://apps.apple.com/redeem?ctx=offercodes\"",
        "let raw = #\"Ignore \\\"quote and https://apps.apple.com/redeem\"#",
        "let multi = \"\"\"",
        "  AppStore.presentOfferCodeRedeemSheet(in: scene)",
        "  \"\"\"",
        "let rawMulti = #\"\"\"",
        "  #still-raw \\#(AppStore.requestReview(in: scene))",
        "  \"\"\"#",
        "let interp = \"Hello \\(flag ? \"yes\" : \"no\") // not a comment\"",
        "let after = @Environment(\\.requestReview)",
    ]
    .join("\n");

    let sanitized = sanitize_swift(&src);
    assert_eq!(
        src.split('\n').count(),
        sanitized.code_only.split('\n').count()
    );
    assert_eq!(
        src.split('\n').count(),
        sanitized.code_and_strings.split('\n').count()
    );

    // Comments stripped from both
    assert!(!sanitized.code_and_strings.contains("nested AppStore"));
    assert!(!sanitized.code_only.contains("nested AppStore"));
    assert!(!sanitized.code_only.contains(".offerCodeRedemption"));

    // String bodies stripped from code_only, preserved in code_and_strings
    assert!(!sanitized.code_only.contains("Call AppStore.requestReview"));
    assert!(!sanitized.code_only.contains("apps.apple.com/redeem"));
    assert!(sanitized
        .code_and_strings
        .contains("https://apps.apple.com/redeem?ctx=offercodes"));
    assert!(sanitized.code_and_strings.contains("not a comment"));

    // Raw & interpolated expressions
    assert!(sanitized
        .code_only
        .contains("AppStore.requestReview(in: scene)"));
    assert!(sanitized.code_only.contains("flag ?"));
    assert!(!sanitized.code_only.contains("yes"));

    // Exact line alignment preserved to the final line
    let lines: Vec<&str> = sanitized.code_only.split('\n').collect();
    assert!(lines[13].contains("\\.requestReview"));
}

#[test]
fn ignores_comments_string_literals_tests_and_build_dirs_and_scans_local_packages() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Non-shipped / false-positive sources that must NOT count
    write_file(
        &root.join("Sources/CommentsOnly.swift"),
        r#"
// @Environment(\.requestReview)
/* .offerCodeRedemption(isPresented: $show)
   https://apps.apple.com/redeem */
let doc = "AppStore.requestReview(in: scene) presentOfferCodeRedeemSheet("
"#,
    );
    write_file(
        &root.join("Tests/AppTests.swift"),
        "func testReview() { AppStore.requestReview(in: scene); _ = \"https://apps.apple.com/redeem\" }\n",
    );
    write_file(
        &root.join("MyAppUITests/FlowUITests.swift"),
        "let x = SKStoreReviewController.requestReview\n",
    );
    write_file(
        &root.join("Sources/InlineTests.swift"),
        "@Environment(\\.requestReview) var r\n",
    );
    write_file(
        &root.join(".build/checkouts/Dep/Sources/Dep.swift"),
        "AppStore.requestReview(in: scene)\n",
    );
    write_file(
        &root.join("DerivedData/Build/Generated.swift"),
        "AppStore.presentOfferCodeRedeemSheet(in: scene)\n",
    );
    write_file(&root.join("Package.swift"), "// AppStore.requestReview\n");

    let report = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: Vec::new(),
        platforms: vec!["ios".into(), "mac".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap();

    assert_eq!(report.files_scanned, 1);
    assert!(report.has_warnings());
    assert_eq!(report.warning_count(), 2);
    assert!(matches!(
        find_status(&report, "review_prompt"),
        CheckStatus::Warned { .. }
    ));
    assert!(matches!(
        find_status(&report, "redeem_code"),
        CheckStatus::Warned { .. }
    ));

    // Local Swift package under GibbousCore/Sources IS scanned
    write_file(
        &root.join("GibbousCore/Sources/ReviewHelper.swift"),
        "import StoreKit\nfunc ask() {\n  SKStoreReviewController.requestReview(in: scene)\n}\n",
    );
    write_file(
        &root.join("GibbousCore/Sources/RedeemHelper.swift"),
        "let redeemURL = URL(string: \"https://apps.apple.com/redeem\")!\n",
    );

    let ok_report = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: Vec::new(),
        platforms: vec!["ios".into(), "mac".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap();

    assert_eq!(ok_report.files_scanned, 3);
    assert!(!ok_report.has_warnings());
    match find_status(&ok_report, "review_prompt") {
        CheckStatus::Passed { evidence } => {
            assert_eq!(evidence.len(), 1);
            assert_eq!(
                evidence[0].path,
                PathBuf::from("GibbousCore/Sources/ReviewHelper.swift")
            );
            assert_eq!(evidence[0].line, 3);
        }
        other => panic!("expected Passed, got {other:?}"),
    }
    match find_status(&ok_report, "redeem_code") {
        CheckStatus::Passed { evidence } => {
            assert_eq!(evidence.len(), 1);
            assert_eq!(
                evidence[0].path,
                PathBuf::from("GibbousCore/Sources/RedeemHelper.swift")
            );
            assert_eq!(evidence[0].line, 1);
        }
        other => panic!("expected Passed, got {other:?}"),
    }
}

#[test]
fn detects_all_review_and_redeem_variants_and_enforces_macos_parity() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Case 1: @Environment(\.requestReview) + .offerCodeRedemption( -> passes on iOS-only, warns on mac+ios
    write_file(
        &root.join("Sources/SettingsView.swift"),
        "struct SettingsView {\n  @Environment(\\.requestReview) private var requestReview\n  var body: some View {\n    Text(\"Hi\").offerCodeRedemption(isPresented: $show)\n  }\n}\n",
    );

    let ios_only = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: Vec::new(),
        platforms: vec!["ios".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap();
    assert!(!ios_only.has_warnings());

    let mac_and_ios = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: Vec::new(),
        platforms: vec!["mac".into(), "ios".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap();
    assert!(mac_and_ios.has_warnings());
    assert!(matches!(
        find_status(&mac_and_ios, "review_prompt"),
        CheckStatus::Passed { .. }
    ));
    match find_status(&mac_and_ios, "redeem_code") {
        CheckStatus::Warned {
            summary,
            partial_evidence,
            ..
        } => {
            assert!(summary.contains("macOS"), "summary: {summary}");
            assert_eq!(partial_evidence.len(), 1);
            assert_eq!(partial_evidence[0].line, 4);
        }
        other => panic!("expected Warned with partial evidence, got {other:?}"),
    }

    // Case 2: freeProductCodeWizard satisfies macOS; presentOfferCodeRedeemSheet & presentCodeRedemptionSheet pass iOS
    write_file(
        &root.join("Sources/SettingsView.swift"),
        "let url = \"macappstores://buy.itunes.apple.com/WebObjects/MZFinance.woa/wa/freeProductCodeWizard\"\n",
    );
    write_file(
        &root.join("Sources/Review.swift"),
        "func r() { AppStore.requestReview(in: scene) }\n",
    );
    let mac_wizard = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: Vec::new(),
        platforms: vec!["mac".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap();
    assert!(!mac_wizard.has_warnings());

    write_file(
        &root.join("Sources/SettingsView.swift"),
        "func redeem() { SKPaymentQueue.default().presentCodeRedemptionSheet() }\n",
    );
    let ios_sk1 = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: Vec::new(),
        platforms: vec!["iphone".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap();
    assert!(!ios_sk1.has_warnings());

    write_file(
        &root.join("Sources/SettingsView.swift"),
        "func redeem() async throws { try await AppStore.presentOfferCodeRedeemSheet(in: scene) }\n",
    );
    let ios_sk2 = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: Vec::new(),
        platforms: vec!["ipad".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap();
    assert!(!ios_sk2.has_warnings());
}

#[test]
fn skips_watch_tv_supports_waivers_custom_patterns_and_source_dir_errors() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_file(
        &root.join("App/Sources/Main.swift"),
        "func onMilestone() { ReviewManager.promptIfReady(); RedeemHelper.open() }\n",
    );
    write_file(
        &root.join("Other/Unscoped.swift"),
        "func r() { AppStore.requestReview(in: scene) }\n",
    );

    // watch + tv skips both checks
    let watch_tv = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: Vec::new(),
        platforms: vec!["watch".into(), "tv".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap();
    assert!(!watch_tv.has_warnings());
    assert!(matches!(
        find_status(&watch_tv, "review_prompt"),
        CheckStatus::Skipped { .. }
    ));
    assert!(matches!(
        find_status(&watch_tv, "redeem_code"),
        CheckStatus::Skipped { .. }
    ));

    // Waivers skip disabled checks
    let waived = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: vec![PathBuf::from("App/Sources")],
        platforms: vec!["mac".into(), "ios".into()],
        check_review_prompt: false,
        check_redeem_code: false,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap();
    assert!(!waived.has_warnings());
    assert_eq!(waived.files_scanned, 1);

    // Custom patterns pass across scoped app_source_dirs
    let custom = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: vec![PathBuf::from("App/Sources")],
        platforms: vec!["mac".into(), "ios".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: vec!["ReviewManager.promptIfReady()".into()],
        redeem_code_patterns: vec!["RedeemHelper.open()".into()],
    })
    .unwrap();
    assert!(!custom.has_warnings());

    // Missing app_source_dirs returns SourceDirNotFound
    let missing_dir = check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: vec![PathBuf::from("DoesNotExist")],
        platforms: vec!["ios".into()],
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap_err();
    assert!(matches!(missing_dir, AppCheckError::SourceDirNotFound(_)));
}

#[test]
fn confirm_hard_warning_and_release_gate_default_to_no_and_respect_flags() {
    let warning_report = AppCheckReport {
        files_scanned: 4,
        findings: vec![CheckFinding {
            name: "redeem_code",
            status: CheckStatus::Warned {
                summary: "Missing Redeem Code flow".into(),
                guidance: "Add Redeem Code button".into(),
                partial_evidence: vec![EvidenceMatch {
                    path: PathBuf::from("Sources/Paywall.swift"),
                    line: 12,
                    signal: ".offerCodeRedemption(".into(),
                }],
            },
        }],
    };

    // Interactive negative / default inputs -> false
    for input in ["\n", "n\n", "no\n", "maybe\n", ""] {
        let mut reader = Cursor::new(input.as_bytes());
        let mut writer = Vec::new();
        let ok = confirm_hard_warning(&warning_report, true, &mut reader, &mut writer).unwrap();
        assert!(!ok, "expected false for input {input:?}");
        let msg = String::from_utf8(writer).unwrap();
        assert!(msg.contains("Proceed anyway? [y/N]: "));
        assert!(msg.contains("redeem_code = false"));
    }

    // Interactive affirmative inputs -> true
    for input in ["y\n", "Y\n", "yes\n", "  YES \n"] {
        let mut reader = Cursor::new(input.as_bytes());
        let mut writer = Vec::new();
        let ok = confirm_hard_warning(&warning_report, true, &mut reader, &mut writer).unwrap();
        assert!(ok, "expected true for input {input:?}");
    }

    // Non-interactive refuses immediately without reading and explains overrides
    let mut non_tty_reader = Cursor::new(b"yes\n");
    let mut non_tty_writer = Vec::new();
    let non_tty_ok = confirm_hard_warning(
        &warning_report,
        false,
        &mut non_tty_reader,
        &mut non_tty_writer,
    )
    .unwrap();
    assert!(!non_tty_ok);
    assert_eq!(non_tty_reader.position(), 0);
    let non_tty_msg = String::from_utf8(non_tty_writer).unwrap();
    assert!(non_tty_msg.contains("--allow-app-warnings"));
    assert!(non_tty_msg.contains("ALLOW_APP_WARNINGS=1"));

    // Release gate: dry_run succeeds with notice
    let mut out = Vec::new();
    let mut err = Vec::new();
    gate_release_app_checks(
        &warning_report,
        true,
        false,
        false,
        &mut Cursor::new(b""),
        &mut out,
        &mut err,
    )
    .unwrap();
    let err_str = String::from_utf8(err).unwrap();
    assert!(err_str.contains("Dry run: release would pause for confirmation"));

    // Release gate: allow_app_warnings succeeds with notice
    let mut out = Vec::new();
    let mut err = Vec::new();
    gate_release_app_checks(
        &warning_report,
        false,
        true,
        false,
        &mut Cursor::new(b""),
        &mut out,
        &mut err,
    )
    .unwrap();
    let err_str = String::from_utf8(err).unwrap();
    assert!(err_str.contains("--allow-app-warnings / ALLOW_APP_WARNINGS=1"));

    // Release gate: interactive "n" aborts with error
    let mut out = Vec::new();
    let mut err = Vec::new();
    let abort_err = gate_release_app_checks(
        &warning_report,
        false,
        false,
        true,
        &mut Cursor::new(b"n\n"),
        &mut out,
        &mut err,
    )
    .unwrap_err();
    assert!(abort_err.to_string().contains("Release aborted"));

    // Release gate: clean report writes ok line to out
    let clean_report = AppCheckReport {
        files_scanned: 3,
        findings: vec![CheckFinding {
            name: "review_prompt",
            status: CheckStatus::Passed {
                evidence: Vec::new(),
            },
        }],
    };
    let mut out = Vec::new();
    let mut err = Vec::new();
    gate_release_app_checks(
        &clean_report,
        false,
        false,
        false,
        &mut Cursor::new(b""),
        &mut out,
        &mut err,
    )
    .unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("app checks ok: scanned 3 Swift file(s)"));
}

#[test]
fn cli_check_app_and_release_gate_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let cwd_repo = tmp.path().join("CwdRepo");
    let target_repo = tmp.path().join("TargetRepo");
    let mock_xcode_root = tmp.path().join("MockXcode");
    let dev_dir = make_mock_gm_xcode(&mock_xcode_root);

    // Put a waived config in CwdRepo to ensure `fuss check-app <TargetRepo>` uses TargetRepo's config
    write_file(
        &cwd_repo.join("fusspot.toml"),
        "[checks]\nreview_prompt = false\nredeem_code = false\n",
    );

    write_file(
        &target_repo.join("Target.xcodeproj/project.pbxproj"),
        "\t\tMARKETING_VERSION = 1.0;\n",
    );
    write_file(
        &target_repo.join("fusspot.toml"),
        r#"
[app]
bundle_id = "com.example.target"
team_id = "TEAM123456"
project = "Target.xcodeproj"

[platforms.mac]
scheme = "Target"

[platforms.ios]
scheme = "Target"
"#,
    );
    write_file(
        &target_repo.join("Sources/App.swift"),
        "struct MainApp {}\n",
    );

    // 1. Missing both features -> exit 1
    let missing_out = run_fuss(&cwd_repo, &["check-app", target_repo.to_str().unwrap()]);
    assert_eq!(missing_out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&missing_out.stdout);
    assert!(stdout.contains("WARN review_prompt"), "stdout:\n{stdout}");
    assert!(stdout.contains("WARN redeem_code"), "stdout:\n{stdout}");

    // 2. Invalid platform -> exit 2
    let bad_plat = run_fuss(&target_repo, &["check-app", "--platform", "android"]);
    assert_eq!(bad_plat.status.code(), Some(2));

    // 3. Missing directory -> exit 2
    let bad_dir = run_fuss(
        &cwd_repo,
        &["check-app", tmp.path().join("MissingDir").to_str().unwrap()],
    );
    assert_eq!(bad_dir.status.code(), Some(2));

    // 4. `fuss release --dry-run` warns cleanly without hanging
    let rel_dry = Command::new(env!("CARGO_BIN_EXE_fuss"))
        .current_dir(&target_repo)
        .args(["release", "--dry-run"])
        .env("ALLOW_DIRTY", "1")
        .env("DEVELOPER_DIR", &dev_dir)
        .env_remove("ALLOW_APP_WARNINGS")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        rel_dry.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&rel_dry.stderr)
    );
    let rel_dry_err = String::from_utf8_lossy(&rel_dry.stderr);
    assert!(
        rel_dry_err.contains("Dry run: release would pause for confirmation"),
        "stderr:\n{rel_dry_err}"
    );

    // 5. `fuss release` non-interactive without --allow-app-warnings aborts (exit 1)
    let rel_abort = Command::new(env!("CARGO_BIN_EXE_fuss"))
        .current_dir(&target_repo)
        .args(["release"])
        .env("ALLOW_DIRTY", "1")
        .env("DEVELOPER_DIR", &dev_dir)
        .env_remove("ALLOW_APP_WARNINGS")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(rel_abort.status.code(), Some(1));
    let rel_abort_err = String::from_utf8_lossy(&rel_abort.stderr);
    assert!(
        rel_abort_err.contains("Release aborted after app inspection warning(s)"),
        "stderr:\n{rel_abort_err}"
    );

    // 6. Adding both implementations makes `fuss check-app` exit 0
    write_file(
        &target_repo.join("Sources/Settings.swift"),
        r#"
struct Settings {
    @Environment(\.requestReview) private var requestReview
    let redeemURL = "https://apps.apple.com/redeem"
}
"#,
    );
    let ok_out = run_fuss(&target_repo, &["check-app"]);
    assert!(
        ok_out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let ok_stdout = String::from_utf8_lossy(&ok_out.stdout);
    assert!(
        ok_stdout.contains("OK   review_prompt"),
        "stdout:\n{ok_stdout}"
    );
    assert!(
        ok_stdout.contains("OK   redeem_code"),
        "stdout:\n{ok_stdout}"
    );
}

fn check_with_platforms(root: &Path, platforms: &[&str]) -> AppCheckReport {
    check_app(&AppCheckOptions {
        repo_root: root.to_path_buf(),
        source_dirs: Vec::new(),
        platforms: platforms.iter().map(|p| (*p).to_string()).collect(),
        check_review_prompt: true,
        check_redeem_code: true,
        review_prompt_patterns: Vec::new(),
        redeem_code_patterns: Vec::new(),
    })
    .unwrap()
}

#[test]
fn detects_heirloom_core_review_prompt_and_warns_when_unwired() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Passing variants: .reviewPrompt(controller:) (single & multiline) and .requestReviewIfEligible(in:)
    let passing_snippets = [
        "ContentView().reviewPrompt(controller: reviewPrompt)\n",
        "ContentView()\n  .reviewPrompt(\n    controller: reviewPrompt\n  )\n",
        "Task { await reviewPrompt.requestReviewIfEligible(in: windowScene) }\n",
        "Task { await reviewPrompt.requestReviewIfEligible(in: viewController) }\n",
    ];
    for (idx, snippet) in passing_snippets.iter().enumerate() {
        let dir = root.join(format!("pass_{idx}"));
        write_file(&dir.join("Sources/App.swift"), snippet);
        let report = check_with_platforms(&dir, &["mac", "ios"]);
        match find_status(&report, "review_prompt") {
            CheckStatus::Passed { evidence } => {
                assert!(
                    !evidence.is_empty(),
                    "expected evidence for snippet {snippet:?}"
                );
            }
            other => panic!("expected Passed for snippet {snippet:?}, got {other:?}"),
        }
    }

    // Unwired / environment-only controller usage warns with partial_evidence and does NOT pass
    let unwired_dir = root.join("unwired");
    write_file(
        &unwired_dir.join("Sources/App.swift"),
        r#"
import ReviewPrompt
import SwiftUI

struct AppView: View {
    let controller = ReviewPromptController(store: store)
    @Environment(\.reviewPromptController) private var envController

    var body: some View {
        ContentView()
            .reviewPromptController(controller)
            .onAppear {
                controller.recordPositiveEvent(requestReviewIfEligible: true)
                _ = controller.requestReviewIfEligible()
            }
    }

    func reviewPrompt(controller: ReviewPromptController) {}
}
"#,
    );
    let unwired_report = check_with_platforms(&unwired_dir, &["mac", "ios"]);
    match find_status(&unwired_report, "review_prompt") {
        CheckStatus::Warned {
            summary,
            guidance,
            partial_evidence,
        } => {
            assert!(
                summary.contains("presentation wiring"),
                "unexpected summary: {summary}"
            );
            assert!(
                guidance.contains(".reviewPrompt(controller:)"),
                "unexpected guidance: {guidance}"
            );
            let signals: Vec<&str> = partial_evidence.iter().map(|m| m.signal.as_str()).collect();
            assert!(
                signals.contains(&"ReviewPromptController"),
                "signals: {signals:?}"
            );
            assert!(
                signals.contains(&".reviewPromptController("),
                "signals: {signals:?}"
            );
            assert!(
                signals.contains(&"@Environment(\\.reviewPromptController)"),
                "signals: {signals:?}"
            );
            assert!(
                signals.contains(&".requestReviewIfEligible()"),
                "signals: {signals:?}"
            );
        }
        other => panic!("expected Warned with partial_evidence, got {other:?}"),
    }

    // Comments, strings, and stub declarations without controller type do NOT pass or emit partial evidence
    let false_pos_dir = root.join("false_positives");
    write_file(
        &false_pos_dir.join("Sources/App.swift"),
        r#"
// ContentView().reviewPrompt(controller: reviewPrompt)
// RedeemCodeButton(controller: paywall, appID: "123")
let docs = ".reviewPrompt(controller: reviewPrompt) RedeemCodeButton(controller: paywall)"
func reviewPrompt(controller: Any) {}
func openRedeemCode() {}
func redeemCodeSheet() {}
"#,
    );
    let fp_report = check_with_platforms(&false_pos_dir, &["mac", "ios"]);
    match find_status(&fp_report, "review_prompt") {
        CheckStatus::Warned {
            partial_evidence, ..
        } => assert!(partial_evidence.is_empty(), "{partial_evidence:?}"),
        other => panic!("expected Warned, got {other:?}"),
    }
    match find_status(&fp_report, "redeem_code") {
        CheckStatus::Warned {
            partial_evidence, ..
        } => assert!(partial_evidence.is_empty(), "{partial_evidence:?}"),
        other => panic!("expected Warned, got {other:?}"),
    }
}

#[test]
fn detects_heirloom_core_redeem_code_and_enforces_macos_parity() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // All cross-platform HeirloomCore APIs pass on ["mac", "ios"]
    let cross_platform_snippets = [
        "RedeemCodeButton(controller: paywall, appID: \"123\")\n",
        "RedeemCodeButton(\"Redeem\", controller: paywall)\n",
        "RedeemCodeButton<Text>(controller: paywall)\n",
        "RedeemCodeButton<Label<Text, Image>>(controller: paywall)\n",
        "RedeemCodeButton.init(controller: paywall)\n",
        "Form { Text(\"Hi\") }.redeemCodeSheet(isPresented: $show, controller: paywall, appID: \"123\")\n",
        "Task { await paywall.openRedeemCode(appID: \"123\") }\n",
        "let url = RedeemCodeURL.url(appID: \"123\")\n",
        "let base = RedeemCodeURL.baseURL\n",
    ];
    for (idx, snippet) in cross_platform_snippets.iter().enumerate() {
        let dir = root.join(format!("redeem_pass_{idx}"));
        write_file(&dir.join("Sources/Settings.swift"), snippet);
        let report = check_with_platforms(&dir, &["mac", "ios"]);
        match find_status(&report, "redeem_code") {
            CheckStatus::Passed { evidence } => {
                assert!(
                    !evidence.is_empty(),
                    "expected evidence for snippet {snippet:?}"
                );
            }
            other => panic!("expected Passed for snippet {snippet:?}, got {other:?}"),
        }
    }

    // Probe-only references must still warn
    let probe_dir = root.join("probe_only");
    write_file(
        &probe_dir.join("Sources/Probe.swift"),
        r#"
let a = RedeemCodeButton.isSupported
let b = RedeemCodeButton<Text>.isSupported
let c = PaywallController.isRedeemCodeSupported
let err = RedeemCodeError.unsupportedPlatform
"#,
    );
    let probe_report = check_with_platforms(&probe_dir, &["mac", "ios"]);
    assert!(matches!(
        find_status(&probe_report, "redeem_code"),
        CheckStatus::Warned { .. }
    ));

    // PaywallController.presentOfferCodeRedeemSheet(in:) passes on iOS-only, warns with partial_evidence on mac+ios
    let ios_sheet_dir = root.join("ios_sheet");
    write_file(
        &ios_sheet_dir.join("Sources/Redeem.swift"),
        "func redeem(scene: UIWindowScene) async throws { try await paywall.presentOfferCodeRedeemSheet(in: scene) }\n",
    );
    let ios_report = check_with_platforms(&ios_sheet_dir, &["ios"]);
    assert!(matches!(
        find_status(&ios_report, "redeem_code"),
        CheckStatus::Passed { .. }
    ));

    let mac_ios_report = check_with_platforms(&ios_sheet_dir, &["mac", "ios"]);
    match find_status(&mac_ios_report, "redeem_code") {
        CheckStatus::Warned {
            summary,
            partial_evidence,
            ..
        } => {
            assert!(summary.contains("macOS"), "summary: {summary}");
            assert_eq!(partial_evidence.len(), 1);
            assert_eq!(
                partial_evidence[0].signal,
                "presentOfferCodeRedeemSheet(in:"
            );
        }
        other => panic!("expected Warned with partial_evidence, got {other:?}"),
    }

    // presentOfferCodeRedeemSheet(from:) (macOS 15+ NSViewController / macOS 27+ NSWindow / OS 27+ UIViewController) passes mac and mac+ios once per line
    let from_sheet_dir = root.join("from_sheet");
    write_file(
        &from_sheet_dir.join("Sources/Redeem.swift"),
        r#"
func redeemMac(targetWindow: NSWindow) async throws {
    _ = try await paywall.presentOfferCodeRedeemSheet(from: targetWindow)
    try await AppStore.presentOfferCodeRedeemSheet(from: hosting)
}
"#,
    );
    for platforms in [&["mac", "ios"][..], &["mac"][..]] {
        let report = check_with_platforms(&from_sheet_dir, platforms);
        match find_status(&report, "redeem_code") {
            CheckStatus::Passed { evidence } => {
                assert_eq!(evidence.len(), 2, "evidence: {evidence:?}");
                assert!(evidence
                    .iter()
                    .all(|m| m.signal == "presentOfferCodeRedeemSheet(from:"));
                assert_eq!(evidence[0].line, 3);
                assert_eq!(evidence[1].line, 4);
            }
            other => panic!("expected Passed for {platforms:?}, got {other:?}"),
        }
    }
}

#[test]
fn cli_check_app_passes_for_heirloom_core_app_without_custom_patterns() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("HeirloomApp");
    write_file(
        &repo.join("HeirloomApp.xcodeproj/project.pbxproj"),
        "\t\tMARKETING_VERSION = 1.0;\n",
    );
    write_file(
        &repo.join("fusspot.toml"),
        r#"
[app]
bundle_id = "com.heirloomlogic.App"
team_id = "TEAM123456"
project = "HeirloomApp.xcodeproj"

[platforms.mac]
scheme = "HeirloomApp"

[platforms.ios]
scheme = "HeirloomApp"
"#,
    );
    write_file(
        &repo.join("Sources/RootView.swift"),
        r#"
import PaywallCore
import ReviewPrompt
import StoreKitPaywall
import SwiftUI

struct RootView: View {
    let reviewPrompt: ReviewPromptController
    let paywall: PaywallController

    var body: some View {
        Form {
            RedeemCodeButton(controller: paywall, appID: "1234567890")
        }
        .reviewPrompt(controller: reviewPrompt)
    }
}
"#,
    );

    let out = run_fuss(&repo, &["check-app"]);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("OK   review_prompt"), "stdout:\n{stdout}");
    assert!(stdout.contains("OK   redeem_code"), "stdout:\n{stdout}");
}
