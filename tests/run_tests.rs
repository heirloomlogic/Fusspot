use std::fs;

use fusspot::config::{load_config, MacLaunchMode};
use fusspot::run::{find_built_app, pick_device, pick_simulator, split_launch_args};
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
}
