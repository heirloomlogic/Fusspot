use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fusspot::config::{load_config, MacLaunchMode};
use fusspot::run::{
    build_xcodebuild_test_args, find_built_app, pick_device, pick_simulator, resolve_test_timeout,
    split_launch_args,
};
use serde_json::json;
use tempfile::TempDir;

#[test]
fn pick_simulator_prefers_booted_then_preferred_and_orders_runtime_tuples() {
    let simctl_json = json!({
        "devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-18-2": [
                {"udid": "U-182", "name": "iPhone 16", "state": "Shutdown", "isAvailable": true}
            ],
            "com.apple.CoreSimulator.SimRuntime.iOS-18-6": [
                {"udid": "U-186-PREF", "name": "iPhone 17 Pro", "state": "Shutdown", "isAvailable": true}
            ],
            "com.apple.CoreSimulator.SimRuntime.iOS-26-1": [
                {"udid": "U-261-IPAD", "name": "iPad Pro 13-inch (M5)", "state": "Booted", "isAvailable": true},
                {"udid": "U-261-BOOTED", "name": "iPhone Air", "state": "Booted", "isAvailable": true},
                {"udid": "U-261-PREF", "name": "iPhone 17 Pro", "state": "Shutdown", "isAvailable": true},
                {"udid": "U-261-UNAVAIL", "name": "iPhone 17 Pro Max", "state": "Shutdown", "isAvailable": false}
            ]
        }
    })
    .to_string();

    // 1. Booted iPhone wins over shutdown preferred
    let picked = pick_simulator(
        &simctl_json,
        "iOS",
        "iPhone",
        Some("iPhone 17 Pro"),
        (18, 6),
        None,
    )
    .unwrap();
    assert_eq!(picked.udid, "U-261-BOOTED");

    // 2. When none booted, preferred name wins on newest runtime (26.1 > 18.6 > 18.2)
    let no_boot_json = simctl_json.replace("\"Booted\"", "\"Shutdown\"");
    let picked = pick_simulator(
        &no_boot_json,
        "iOS",
        "iPhone",
        Some("iPhone 17 Pro"),
        (18, 6),
        None,
    )
    .unwrap();
    assert_eq!(picked.udid, "U-261-PREF");

    // 3. Explicit override by UDID and by name (skipping unavailable)
    let by_udid = pick_simulator(
        &simctl_json,
        "iOS",
        "iPhone",
        None,
        (18, 6),
        Some("U-186-PREF"),
    )
    .unwrap();
    assert_eq!(by_udid.udid, "U-186-PREF");

    let unavail_err = pick_simulator(
        &simctl_json,
        "iOS",
        "iPhone",
        None,
        (18, 6),
        Some("iPhone 17 Pro Max"),
    )
    .unwrap_err();
    assert!(unavail_err
        .to_string()
        .contains("xcrun simctl list devices available"));

    // 4. Minimum runtime requirement rejects older runtimes
    let too_old = pick_simulator(&simctl_json, "iOS", "iPhone", None, (27, 0), None).unwrap_err();
    assert!(too_old
        .to_string()
        .contains("no available iOS 27.0+ iPhone Simulator"));
}

#[test]
fn pick_device_filters_normalizes_and_ranks_wired_connected_first() {
    let devicectl_json = json!({
        "result": {
            "devices": [
                {
                    "identifier": "sim-1",
                    "hardwareProperties": {"reality": "simulated", "platform": "iOS", "deviceType": "iPhone", "udid": "SIM-UDID"},
                    "connectionProperties": {"pairingState": "paired", "tunnelState": "connected", "transportType": "wired"},
                    "deviceProperties": {"name": "Simulated iPhone"}
                },
                {
                    "identifier": "unpaired-1",
                    "hardwareProperties": {"reality": "physical", "platform": "iOS", "deviceType": "iPhone", "udid": "UNPAIRED-UDID"},
                    "connectionProperties": {"pairingState": "unpaired", "tunnelState": "connected", "transportType": "wired"},
                    "deviceProperties": {"name": "Unpaired iPhone"}
                },
                {
                    "identifier": "ipad-1",
                    "hardwareProperties": {"reality": "physical", "platform": "iOS", "deviceType": "iPad", "udid": "IPAD-UDID"},
                    "connectionProperties": {"pairingState": "paired", "tunnelState": "connected", "transportType": "wired"},
                    "deviceProperties": {"name": "Studio iPad"}
                },
                {
                    "identifier": "iphone-wireless",
                    "hardwareProperties": {"reality": "physical", "platform": "iOS", "deviceType": "iPhone", "udid": "WIRELESS-UDID"},
                    "connectionProperties": {"pairingState": "paired", "tunnelState": "connected", "transportType": "localNetwork"},
                    "deviceProperties": {"name": "Chris\u{2019}s\u{00a0}iPhone"}
                },
                {
                    "identifier": "iphone-wired",
                    "hardwareProperties": {"reality": "physical", "platform": "iOS", "deviceType": "iPhone", "udid": "WIRED-UDID"},
                    "connectionProperties": {"pairingState": "paired", "tunnelState": "connected", "transportType": "wired"},
                    "deviceProperties": {"name": "Desk iPhone"}
                },
                {
                    "identifier": "iphone-away",
                    "hardwareProperties": {"reality": "physical", "platform": "iOS", "deviceType": "iPhone", "udid": "AWAY-UDID"},
                    "connectionProperties": {"pairingState": "paired", "tunnelState": "unavailable", "transportType": "localNetwork"},
                    "deviceProperties": {"name": "Travel iPhone"}
                }
            ]
        }
    })
    .to_string();

    // 1. Default auto-pick prefers wired connected physical iPhone
    let picked = pick_device(&devicectl_json, "iOS", "iPhone", None).unwrap();
    assert_eq!(picked.udid, "WIRED-UDID");

    // 2. Smart quote + NBSP normalization matches ASCII apostrophe + regular space
    let picked_norm =
        pick_device(&devicectl_json, "iOS", "iPhone", Some("Chris's iPhone")).unwrap();
    assert_eq!(picked_norm.udid, "WIRELESS-UDID");

    // 3. Device type isolation picks iPad separately from iPhone
    let picked_ipad = pick_device(&devicectl_json, "iOS", "iPad", None).unwrap();
    assert_eq!(picked_ipad.udid, "IPAD-UDID");

    // 4. Unavailable device skipped by default, but selectable by explicit name
    let explicit_away =
        pick_device(&devicectl_json, "iOS", "iPhone", Some("Travel iPhone")).unwrap();
    assert_eq!(explicit_away.udid, "AWAY-UDID");

    // 5. Missing platform/type returns clear error
    let missing = pick_device(&devicectl_json, "tvOS", "appleTV", None).unwrap_err();
    assert!(missing
        .to_string()
        .contains("no paired appleTV (tvOS) device within reach"));
}

#[test]
fn split_launch_args_handles_quotes_and_escapes() {
    assert!(split_launch_args("   \t ").is_empty());
    assert_eq!(
        split_launch_args(r#"-face "waxing gibbous" --note 'hello world' plain\ arg"#),
        vec![
            "-face",
            "waxing gibbous",
            "--note",
            "hello world",
            "plain arg"
        ]
    );
    assert_eq!(
        split_launch_args(r#"--msg "hello \"world\"" -KTAutoplay YES"#),
        vec!["--msg", r#"hello "world""#, "-KTAutoplay", "YES"]
    );
}

#[test]
fn find_built_app_supports_product_name_and_unique_fallback() {
    let tmp = TempDir::new().unwrap();
    let products = tmp.path().join("Debug");
    fs::create_dir_all(products.join("Kitaka.app")).unwrap();

    // Explicit product_name resolves when scheme differs
    let explicit = find_built_app(&products, "KitakaMac", Some("Kitaka")).unwrap();
    assert_eq!(explicit, products.join("Kitaka.app"));

    // Unique fallback works even without product_name
    let fallback = find_built_app(&products, "KitakaMac", None).unwrap();
    assert_eq!(fallback, products.join("Kitaka.app"));

    // Ambiguous directory errors cleanly when product_name missing and multiple apps present
    fs::create_dir_all(products.join("Other.app")).unwrap();
    assert!(find_built_app(&products, "KitakaMac", None).is_err());
}

#[test]
fn parses_run_config_and_filters_resolved_package_flag() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("fusspot.toml");
    fs::write(
        &cfg_path,
        r#"
[app]
bundle_id = "com.heirloomlogic.kitaka"
team_id = "K23JVP3VA8"
project = "Apple/Kitaka.xcodeproj"
archive_flags = ["-skipPackagePluginValidation", "-skipMacroValidation", "-onlyUsePackageVersionsFromResolvedFile"]

[platforms.mac]
scheme = "KitakaMac"
product_name = "Kitaka"

[platforms.ios]
scheme = "Kitaka"
min_runtime = "18.6"
preferred_simulator = "iPhone 17 Pro"

[run]
derived_data = "build/DerivedData"
mac_launch = "open"

[run.simulators]
tv = "Apple TV 4K (3rd generation)"
"#,
    )
    .unwrap();

    let loaded = load_config(&cfg_path).unwrap();
    let app = loaded.require_app().unwrap();
    assert_eq!(loaded.config.run.configuration, "Debug");
    assert_eq!(loaded.config.run.mac_launch, MacLaunchMode::Open);
    assert_eq!(
        loaded.config.run.effective_build_flags(app),
        vec!["-skipPackagePluginValidation", "-skipMacroValidation"]
    );
    assert_eq!(
        loaded.config.platforms["mac"].product_name.as_deref(),
        Some("Kitaka")
    );
    assert_eq!(
        loaded.config.platforms["ios"].min_runtime.as_deref(),
        Some("18.6")
    );
    assert_eq!(loaded.config.run.test_timeout, 600);
}

#[test]
fn parses_run_test_timeout_and_rejects_negative_values() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("fusspot.toml");
    fs::write(
        &cfg_path,
        r#"
[app]
bundle_id = "com.heirloomlogic.demo"
team_id = "K23JVP3VA8"
project = "Demo.xcodeproj"

[platforms.mac]
scheme = "Demo"

[run]
test_timeout = 120
"#,
    )
    .unwrap();

    let loaded = load_config(&cfg_path).unwrap();
    assert_eq!(loaded.config.run.test_timeout, 120);

    let zero_cfg_path = tmp.path().join("zero-fusspot.toml");
    fs::write(
        &zero_cfg_path,
        r#"
[app]
bundle_id = "com.heirloomlogic.demo"
team_id = "K23JVP3VA8"
project = "Demo.xcodeproj"

[run]
test_timeout = 0
"#,
    )
    .unwrap();
    let zero_loaded = load_config(&zero_cfg_path).unwrap();
    assert_eq!(zero_loaded.config.run.test_timeout, 0);

    let omitted_cfg_path = tmp.path().join("omitted-fusspot.toml");
    fs::write(
        &omitted_cfg_path,
        r#"
[app]
bundle_id = "com.heirloomlogic.demo"
team_id = "K23JVP3VA8"
project = "Demo.xcodeproj"
"#,
    )
    .unwrap();
    let omitted_loaded = load_config(&omitted_cfg_path).unwrap();
    assert_eq!(omitted_loaded.config.run.test_timeout, 600);

    let bad_cfg_path = tmp.path().join("bad-fusspot.toml");
    fs::write(
        &bad_cfg_path,
        r#"
[app]
bundle_id = "com.heirloomlogic.demo"
team_id = "K23JVP3VA8"
project = "Demo.xcodeproj"

[run]
test_timeout = -5
"#,
    )
    .unwrap();
    assert!(load_config(&bad_cfg_path).is_err());
}

#[test]
fn resolve_test_timeout_handles_precedence_and_zero_disable() {
    assert_eq!(resolve_test_timeout(None, 600), Some(600));
    assert_eq!(resolve_test_timeout(None, 120), Some(120));
    assert_eq!(resolve_test_timeout(Some(45), 120), Some(45));
    assert_eq!(resolve_test_timeout(Some(0), 120), None);
    assert_eq!(resolve_test_timeout(None, 0), None);
    assert_eq!(resolve_test_timeout(Some(30), 0), Some(30));
}

#[test]
fn build_xcodebuild_test_args_injects_and_dedupes_timeout_flags() {
    let project = Path::new("/tmp/Demo.xcodeproj");
    let derived_data = Path::new("/tmp/.context/DerivedData");
    let build_flags = vec!["-skipMacroValidation".to_string()];
    let to_strings = |args: Vec<OsString>| -> Vec<String> {
        args.into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    };

    // None / 0 inject no timeout flags
    for disabled in [None, Some(0)] {
        let args = to_strings(build_xcodebuild_test_args(
            project,
            "Demo",
            "platform=macOS",
            derived_data,
            &build_flags,
            disabled,
            &["-only-testing:DemoTests".to_string()],
        ));
        assert_eq!(
            args,
            vec![
                "test",
                "-project",
                "/tmp/Demo.xcodeproj",
                "-scheme",
                "Demo",
                "-destination",
                "platform=macOS",
                "-derivedDataPath",
                "/tmp/.context/DerivedData",
                "-skipMacroValidation",
                "-only-testing:DemoTests",
            ]
        );
    }

    // Some(120) injects both timeout flags between build_flags and extra_args
    let args = to_strings(build_xcodebuild_test_args(
        project,
        "Demo",
        "platform=macOS",
        derived_data,
        &build_flags,
        Some(120),
        &["-only-testing:DemoTests".to_string()],
    ));
    assert_eq!(
        args,
        vec![
            "test",
            "-project",
            "/tmp/Demo.xcodeproj",
            "-scheme",
            "Demo",
            "-destination",
            "platform=macOS",
            "-derivedDataPath",
            "/tmp/.context/DerivedData",
            "-skipMacroValidation",
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "120",
            "-only-testing:DemoTests",
        ]
    );

    // extra_args explicitly disabling timeouts injects neither flag
    let args = to_strings(build_xcodebuild_test_args(
        project,
        "Demo",
        "platform=macOS",
        derived_data,
        &build_flags,
        Some(120),
        &["-test-timeouts-enabled".to_string(), "NO".to_string()],
    ));
    assert_eq!(
        args,
        vec![
            "test",
            "-project",
            "/tmp/Demo.xcodeproj",
            "-scheme",
            "Demo",
            "-destination",
            "platform=macOS",
            "-derivedDataPath",
            "/tmp/.context/DerivedData",
            "-skipMacroValidation",
            "-test-timeouts-enabled",
            "NO",
        ]
    );

    // extra_args specifying allowance injects only -test-timeouts-enabled YES
    let args = to_strings(build_xcodebuild_test_args(
        project,
        "Demo",
        "platform=macOS",
        derived_data,
        &build_flags,
        Some(120),
        &[
            "-default-test-execution-time-allowance".to_string(),
            "300".to_string(),
        ],
    ));
    assert_eq!(
        args,
        vec![
            "test",
            "-project",
            "/tmp/Demo.xcodeproj",
            "-scheme",
            "Demo",
            "-destination",
            "platform=macOS",
            "-derivedDataPath",
            "/tmp/.context/DerivedData",
            "-skipMacroValidation",
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "300",
        ]
    );

    // build_flags specifying -test-timeouts-enabled YES injects only allowance
    let flags_with_enabled = vec![
        "-skipMacroValidation".to_string(),
        "-test-timeouts-enabled".to_string(),
        "YES".to_string(),
    ];
    let args = to_strings(build_xcodebuild_test_args(
        project,
        "Demo",
        "platform=macOS",
        derived_data,
        &flags_with_enabled,
        Some(120),
        &[],
    ));
    assert_eq!(
        args,
        vec![
            "test",
            "-project",
            "/tmp/Demo.xcodeproj",
            "-scheme",
            "Demo",
            "-destination",
            "platform=macOS",
            "-derivedDataPath",
            "/tmp/.context/DerivedData",
            "-skipMacroValidation",
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "120",
        ]
    );

    // extra_args providing both flags injects neither
    let args = to_strings(build_xcodebuild_test_args(
        project,
        "Demo",
        "platform=macOS",
        derived_data,
        &build_flags,
        Some(120),
        &[
            "-test-timeouts-enabled".to_string(),
            "YES".to_string(),
            "-default-test-execution-time-allowance".to_string(),
            "300".to_string(),
        ],
    ));
    assert_eq!(
        args,
        vec![
            "test",
            "-project",
            "/tmp/Demo.xcodeproj",
            "-scheme",
            "Demo",
            "-destination",
            "platform=macOS",
            "-derivedDataPath",
            "/tmp/.context/DerivedData",
            "-skipMacroValidation",
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "300",
        ]
    );
}

struct FussTestHarness {
    _tmp: TempDir,
    repo_dir: PathBuf,
    bin_dir: PathBuf,
    args_out: PathBuf,
}

impl FussTestHarness {
    fn new(config_timeout: Option<u64>) -> Self {
        let tmp = TempDir::new().unwrap();
        let repo_dir = tmp.path().join("repo");
        let bin_dir = tmp.path().join("bin");
        let args_out = tmp.path().join("xcodebuild-args.txt");
        fs::create_dir_all(&repo_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        let timeout_line = match config_timeout {
            Some(secs) => format!("test_timeout = {secs}\n"),
            None => String::new(),
        };
        fs::write(
            repo_dir.join("fusspot.toml"),
            format!(
                r#"
[app]
bundle_id = "com.heirloomlogic.demo"
team_id = "K23JVP3VA8"
project = "Demo.xcodeproj"

[platforms.mac]
scheme = "Demo"

[run]
{timeout_line}"#
            ),
        )
        .unwrap();

        let mock_xcodebuild = bin_dir.join("xcodebuild");
        fs::write(
            &mock_xcodebuild,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARGS_OUT\"\n",
        )
        .unwrap();
        let mut perms = fs::metadata(&mock_xcodebuild).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_xcodebuild, perms).unwrap();

        Self {
            _tmp: tmp,
            repo_dir,
            bin_dir,
            args_out,
        }
    }

    fn run_fuss(&self, args: &[&str], timeout_env: Option<&str>) -> Output {
        let _ = fs::remove_file(&self.args_out);
        let path_env = format!(
            "{}:{}",
            self.bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fuss"));
        cmd.current_dir(&self.repo_dir)
            .args(args)
            .env("PATH", path_env)
            .env("ARGS_OUT", &self.args_out)
            .env_remove("DRY_RUN");
        match timeout_env {
            Some(val) => {
                cmd.env("TEST_TIMEOUT", val);
            }
            None => {
                cmd.env_remove("TEST_TIMEOUT");
            }
        }
        cmd.output().unwrap()
    }

    fn recorded_args(&self) -> Vec<String> {
        fs::read_to_string(&self.args_out)
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }
}

#[test]
fn cli_test_timeout_precedence_env_and_dry_run() {
    let harness = FussTestHarness::new(Some(90));

    // 1. Default config timeout (90s)
    let out = harness.run_fuss(&["test", "mac"], None);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("(timeout: 90s)"), "stdout: {stdout}");
    let args = harness.recorded_args();
    assert!(args.windows(4).any(|w| w
        == [
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "90"
        ]));

    // 2. --timeout 45 overrides config timeout
    let out = harness.run_fuss(&["test", "mac", "--timeout", "45"], None);
    assert!(out.status.success());
    let args = harness.recorded_args();
    assert!(args.windows(4).any(|w| w
        == [
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "45"
        ]));

    // 3. --timeout 0 disables config timeout
    let out = harness.run_fuss(&["test", "mac", "--timeout", "0"], None);
    assert!(out.status.success());
    let args = harness.recorded_args();
    assert!(!args.iter().any(|a| a == "-test-timeouts-enabled"));
    assert!(!args
        .iter()
        .any(|a| a == "-default-test-execution-time-allowance"));

    // 4. TEST_TIMEOUT=30 overrides config timeout
    let out = harness.run_fuss(&["test", "mac"], Some("30"));
    assert!(out.status.success());
    let args = harness.recorded_args();
    assert!(args.windows(4).any(|w| w
        == [
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "30"
        ]));

    // 5. TEST_TIMEOUT=0 disables config timeout
    let out = harness.run_fuss(&["test", "mac"], Some("0"));
    assert!(out.status.success());
    let args = harness.recorded_args();
    assert!(!args.iter().any(|a| a == "-test-timeouts-enabled"));
    assert!(!args
        .iter()
        .any(|a| a == "-default-test-execution-time-allowance"));

    // 6. TEST_TIMEOUT="" falls back to config timeout (90s)
    let out = harness.run_fuss(&["test", "mac"], Some(""));
    assert!(out.status.success());
    let args = harness.recorded_args();
    assert!(args.windows(4).any(|w| w
        == [
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "90"
        ]));

    // 7. TEST_TIMEOUT=bogus exits 2 with clear error on stderr
    let out = harness.run_fuss(&["test", "mac"], Some("bogus"));
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("TEST_TIMEOUT"), "stderr: {stderr}");

    // 8. TEST_TIMEOUT=bogus + --timeout 60 succeeds with 60s (CLI takes precedence)
    let out = harness.run_fuss(&["test", "mac", "--timeout", "60"], Some("bogus"));
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let args = harness.recorded_args();
    assert!(args.windows(4).any(|w| w
        == [
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "60"
        ]));

    // 9. --dry-run prints timeout=90s when active, omits timeout= when disabled
    let out = harness.run_fuss(&["test", "mac", "--dry-run"], None);
    assert!(out.status.success());
    assert!(!harness.args_out.exists());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("timeout=90s"), "stdout: {stdout}");

    let out = harness.run_fuss(&["test", "mac", "--dry-run", "--timeout", "0"], None);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("timeout="), "stdout: {stdout}");

    let out = harness.run_fuss(
        &[
            "test",
            "mac",
            "--dry-run",
            "--",
            "-test-timeouts-enabled",
            "NO",
        ],
        None,
    );
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("timeout="), "stdout: {stdout}");

    // 10. Omitted [run].test_timeout defaults to 600s (10 minutes), and --timeout 0 disables it
    let default_harness = FussTestHarness::new(None);
    let out = default_harness.run_fuss(&["test", "mac"], None);
    assert!(out.status.success());
    let args = default_harness.recorded_args();
    assert!(args.windows(4).any(|w| w
        == [
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "600"
        ]));
    let out = default_harness.run_fuss(&["test", "mac", "--dry-run"], None);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("timeout=600s"), "stdout: {stdout}");

    let out = default_harness.run_fuss(&["test", "mac", "--timeout", "0"], None);
    assert!(out.status.success());
    let args = default_harness.recorded_args();
    assert!(!args.iter().any(|a| a == "-test-timeouts-enabled"));
    assert!(!args
        .iter()
        .any(|a| a == "-default-test-execution-time-allowance"));

    // 11. Explicit test_timeout = 0 in fusspot.toml disables timeouts by default, and --timeout 45 re-enables
    let disabled_harness = FussTestHarness::new(Some(0));
    let out = disabled_harness.run_fuss(&["test", "mac"], None);
    assert!(out.status.success());
    let args = disabled_harness.recorded_args();
    assert!(!args.iter().any(|a| a == "-test-timeouts-enabled"));
    assert!(!args
        .iter()
        .any(|a| a == "-default-test-execution-time-allowance"));

    let out = disabled_harness.run_fuss(&["test", "mac", "--timeout", "45"], None);
    assert!(out.status.success());
    let args = disabled_harness.recorded_args();
    assert!(args.windows(4).any(|w| w
        == [
            "-test-timeouts-enabled",
            "YES",
            "-default-test-execution-time-allowance",
            "45"
        ]));
}
