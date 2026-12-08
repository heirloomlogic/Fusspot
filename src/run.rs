use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::ValueEnum;
use regex::Regex;
use serde_json::Value;
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::config::{AppConfig, ConfigError, LoadedConfig, MacLaunchMode, PlatformConfig};
use crate::xcode::{read_plist_string, xcode_select_path};

#[derive(Debug, Error)]
pub enum RunError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RunTarget {
    #[value(alias = "macos")]
    Mac,
    #[value(alias = "ios", alias = "sim")]
    Iphone,
    Ipad,
    #[value(alias = "tvos")]
    Tv,
    #[value(alias = "watchos")]
    Watch,
}

impl RunTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            RunTarget::Mac => "mac",
            RunTarget::Iphone => "iphone",
            RunTarget::Ipad => "ipad",
            RunTarget::Tv => "tv",
            RunTarget::Watch => "watch",
        }
    }

    pub fn platform_lookup_keys(self) -> &'static [&'static str] {
        match self {
            RunTarget::Mac => &["mac"],
            RunTarget::Iphone => &["iphone", "ios"],
            RunTarget::Ipad => &["ipad", "ios"],
            RunTarget::Tv => &["tv"],
            RunTarget::Watch => &["watch"],
        }
    }

    pub fn sim_family(self) -> &'static str {
        match self {
            RunTarget::Mac => "macOS",
            RunTarget::Iphone | RunTarget::Ipad => "iOS",
            RunTarget::Tv => "tvOS",
            RunTarget::Watch => "watchOS",
        }
    }

    pub fn sim_device_kind(self) -> &'static str {
        match self {
            RunTarget::Mac => "Mac",
            RunTarget::Iphone => "iPhone",
            RunTarget::Ipad => "iPad",
            RunTarget::Tv => "Apple TV",
            RunTarget::Watch => "Apple Watch",
        }
    }

    pub fn default_preferred_simulator(self) -> Option<&'static str> {
        match self {
            RunTarget::Mac => None,
            RunTarget::Iphone => Some("iPhone 17 Pro"),
            RunTarget::Ipad => Some("iPad Pro 13-inch (M5)"),
            RunTarget::Tv => Some("Apple TV 4K (3rd generation)"),
            RunTarget::Watch => Some("Apple Watch Series 11 (46mm)"),
        }
    }

    pub fn devicectl_platform_and_type(self) -> (&'static str, &'static str) {
        match self {
            RunTarget::Mac => ("macOS", "mac"),
            RunTarget::Iphone => ("iOS", "iPhone"),
            RunTarget::Ipad => ("iOS", "iPad"),
            RunTarget::Tv => ("tvOS", "appleTV"),
            RunTarget::Watch => ("watchOS", "appleWatch"),
        }
    }

    pub fn products_subdir(self, configuration: &str, device: bool) -> String {
        match self {
            RunTarget::Mac => configuration.to_string(),
            RunTarget::Iphone | RunTarget::Ipad => format!(
                "{configuration}-{}",
                if device {
                    "iphoneos"
                } else {
                    "iphonesimulator"
                }
            ),
            RunTarget::Tv => format!(
                "{configuration}-{}",
                if device {
                    "appletvos"
                } else {
                    "appletvsimulator"
                }
            ),
            RunTarget::Watch => format!(
                "{configuration}-{}",
                if device { "watchos" } else { "watchsimulator" }
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedDevice {
    pub udid: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub target: RunTarget,
    pub device: bool,
    pub device_name: Option<String>,
    pub simulator: Option<String>,
    pub configuration: Option<String>,
    pub build_only: bool,
    pub generic: bool,
    pub open_app: bool,
    pub dry_run: bool,
    pub launch_args: Option<String>,
    pub app_args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TestOptions {
    pub target: RunTarget,
    pub simulator: Option<String>,
    pub timeout: Option<u64>,
    pub dry_run: bool,
    pub extra_args: Vec<String>,
}

/// Resolve the effective per-test timeout in seconds.
///
/// CLI/env overrides config, and `0` disables any configured timeout.
pub fn resolve_test_timeout(cli_timeout: Option<u64>, config_timeout: u64) -> Option<u64> {
    match cli_timeout.unwrap_or(config_timeout) {
        0 => None,
        secs => Some(secs),
    }
}

fn resolve_timeout_flags(
    build_flags: &[String],
    extra_args: &[String],
    test_timeout: Option<u64>,
) -> (Vec<String>, Option<u64>) {
    let Some(secs) = test_timeout.filter(|&s| s > 0) else {
        return (Vec::new(), None);
    };

    let mut has_timeouts_enabled = false;
    let mut timeouts_explicitly_disabled = false;
    let mut has_default_allowance = false;

    for slice in [build_flags, extra_args] {
        for (idx, arg) in slice.iter().enumerate() {
            if arg == "-test-timeouts-enabled" {
                has_timeouts_enabled = true;
                timeouts_explicitly_disabled = slice
                    .get(idx + 1)
                    .is_some_and(|val| val.eq_ignore_ascii_case("NO"));
            } else if arg == "-default-test-execution-time-allowance" {
                has_default_allowance = true;
            }
        }
    }

    if timeouts_explicitly_disabled {
        return (Vec::new(), None);
    }

    let mut flags = Vec::new();
    let mut injected_allowance = None;
    if !has_timeouts_enabled {
        flags.push("-test-timeouts-enabled".to_string());
        flags.push("YES".to_string());
    }
    if !has_default_allowance {
        flags.push("-default-test-execution-time-allowance".to_string());
        flags.push(secs.to_string());
        injected_allowance = Some(secs);
    }
    (flags, injected_allowance)
}

/// Build the full `xcodebuild` argument vector for `fuss test`.
#[allow(clippy::too_many_arguments)]
pub fn build_xcodebuild_test_args(
    project_path: &Path,
    scheme: &str,
    destination: &str,
    derived_data: &Path,
    build_flags: &[String],
    test_timeout: Option<u64>,
    extra_args: &[String],
) -> Vec<OsString> {
    let (timeout_flags, _) = resolve_timeout_flags(build_flags, extra_args, test_timeout);
    let mut args = vec![
        OsString::from("test"),
        OsString::from("-project"),
        project_path.as_os_str().to_os_string(),
        OsString::from("-scheme"),
        OsString::from(scheme),
        OsString::from("-destination"),
        OsString::from(destination),
        OsString::from("-derivedDataPath"),
        derived_data.as_os_str().to_os_string(),
    ];
    args.extend(build_flags.iter().map(|s| OsString::from(s.as_str())));
    args.extend(timeout_flags.into_iter().map(OsString::from));
    args.extend(extra_args.iter().map(|s| OsString::from(s.as_str())));
    args
}

pub fn parse_min_runtime(raw: &str) -> Result<(u64, u64), RunError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RunError::Failed("empty min_runtime value".to_string()));
    }
    let mut parts = trimmed.split('.');
    let major = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| RunError::Failed(format!("invalid min_runtime '{raw}'")))?;
    let minor = match parts.next() {
        Some(s) => s
            .parse::<u64>()
            .map_err(|_| RunError::Failed(format!("invalid min_runtime '{raw}'")))?,
        None => 0,
    };
    if parts.next().is_some() {
        return Err(RunError::Failed(format!("invalid min_runtime '{raw}'")));
    }
    Ok((major, minor))
}

pub fn normalize_device_label(s: &str) -> String {
    s.replace(['\u{00a0}', '\u{202f}'], " ")
        .replace(['\u{2018}', '\u{2019}'], "'")
        .trim()
        .to_lowercase()
}

/// Split a shell-like `LAUNCH_ARGS` string respecting single quotes, double quotes, and backslash escapes.
pub fn split_launch_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for ch in raw.chars() {
        if escape {
            current.push(ch);
            in_token = true;
            escape = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            in_token = true;
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escape = true,
                _ => current.push(ch),
            }
            in_token = true;
            continue;
        }
        match ch {
            '\\' => {
                escape = true;
                in_token = true;
            }
            '\'' => {
                in_single = true;
                in_token = true;
            }
            '"' => {
                in_double = true;
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    args.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            c => {
                current.push(c);
                in_token = true;
            }
        }
    }

    if in_token {
        args.push(current);
    }
    args
}

pub fn pick_simulator(
    simctl_json: &str,
    family: &str,
    kind: &str,
    preferred: Option<&str>,
    min_ver: (u64, u64),
    override_sim: Option<&str>,
) -> Result<PickedDevice, RunError> {
    let parsed: Value = serde_json::from_str(simctl_json)
        .map_err(|e| RunError::Failed(format!("failed to parse xcrun simctl JSON: {e}")))?;
    let devices_map = parsed
        .get("devices")
        .and_then(|v| v.as_object())
        .ok_or_else(|| {
            RunError::Failed("unexpected xcrun simctl JSON: missing \"devices\" object".to_string())
        })?;

    let runtime_re = Regex::new(&format!(
        r"SimRuntime\.{}-(\d+)(?:-(\d+))?",
        regex::escape(family)
    ))
    .expect("valid regex");

    struct SimCandidate {
        version: (u64, u64),
        is_booted: bool,
        udid: String,
        name: String,
    }

    let mut candidates = Vec::new();
    for (runtime, entries_val) in devices_map {
        let Some(caps) = runtime_re.captures(runtime) else {
            continue;
        };
        let major: u64 = caps[1].parse().unwrap_or(0);
        let minor: u64 = caps
            .get(2)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        let version = (major, minor);
        if version < min_ver {
            continue;
        }
        let Some(entries) = entries_val.as_array() else {
            continue;
        };
        for entry in entries {
            if entry.get("isAvailable").and_then(|v| v.as_bool()) == Some(false) {
                continue;
            }
            let Some(udid) = entry.get("udid").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(name) = entry.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let is_booted = entry.get("state").and_then(|v| v.as_str()) == Some("Booted");
            candidates.push(SimCandidate {
                version,
                is_booted,
                udid: udid.to_string(),
                name: name.to_string(),
            });
        }
    }

    let newest = |filtered: Vec<&SimCandidate>| -> Option<PickedDevice> {
        let mut best: Option<&SimCandidate> = None;
        for cand in filtered {
            let key = (cand.version, cand.is_booted);
            match best {
                Some(cur) if key <= (cur.version, cur.is_booted) => {}
                _ => best = Some(cand),
            }
        }
        best.map(|c| PickedDevice {
            udid: c.udid.clone(),
            name: c.name.clone(),
        })
    };

    let min_str = format!("{}.{}", min_ver.0, min_ver.1);
    if let Some(ov) = override_sim.map(str::trim).filter(|s| !s.is_empty()) {
        let ov_norm = normalize_device_label(ov);
        let matches: Vec<&SimCandidate> = candidates
            .iter()
            .filter(|c| c.udid == ov || c.name == ov || normalize_device_label(&c.name) == ov_norm)
            .collect();
        return newest(matches).ok_or_else(|| {
            RunError::Failed(format!(
                "no available {family} {min_str}+ Simulator named {ov:?}\n       xcrun simctl list devices available   # to see what is installed"
            ))
        });
    }

    let booted_matches: Vec<&SimCandidate> = candidates
        .iter()
        .filter(|c| c.is_booted && c.name.starts_with(kind))
        .collect();
    if let Some(picked) = newest(booted_matches) {
        return Ok(picked);
    }

    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        let pref_norm = normalize_device_label(pref);
        let pref_matches: Vec<&SimCandidate> = candidates
            .iter()
            .filter(|c| c.name == pref || normalize_device_label(&c.name) == pref_norm)
            .collect();
        if let Some(picked) = newest(pref_matches) {
            return Ok(picked);
        }
    }

    let kind_matches: Vec<&SimCandidate> = candidates
        .iter()
        .filter(|c| c.name.starts_with(kind))
        .collect();
    newest(kind_matches).ok_or_else(|| {
        RunError::Failed(format!(
            "no available {family} {min_str}+ {kind} Simulator; install a runtime in Xcode > Settings > Components"
        ))
    })
}

pub fn pick_device(
    devicectl_json: &str,
    platform: &str,
    device_type: &str,
    wanted: Option<&str>,
) -> Result<PickedDevice, RunError> {
    let parsed: Value = serde_json::from_str(devicectl_json)
        .map_err(|e| RunError::Failed(format!("failed to parse xcrun devicectl JSON: {e}")))?;
    let devices = parsed
        .pointer("/result/devices")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            RunError::Failed(
                "unexpected xcrun devicectl JSON: missing \"result.devices\" array".to_string(),
            )
        })?;

    let wanted_trimmed = wanted.map(str::trim).filter(|s| !s.is_empty());
    let wanted_norm = wanted_trimmed.map(normalize_device_label);

    struct DevCandidate {
        rank: (u8, u8, String),
        udid: String,
        name: String,
    }

    let mut matches = Vec::new();
    for device in devices {
        let hardware = device.get("hardwareProperties");
        let connection = device.get("connectionProperties");
        let props = device.get("deviceProperties");

        let reality = hardware
            .and_then(|h| h.get("reality"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let hw_platform = hardware
            .and_then(|h| h.get("platform"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let hw_type = hardware
            .and_then(|h| h.get("deviceType"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let pairing = connection
            .and_then(|c| c.get("pairingState"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if reality != "physical"
            || hw_platform != platform
            || !hw_type.eq_ignore_ascii_case(device_type)
            || pairing != "paired"
        {
            continue;
        }

        let name = props
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let udid = hardware
            .and_then(|h| h.get("udid"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let ident = device
            .get("identifier")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if let (Some(w), Some(w_norm)) = (wanted_trimmed, wanted_norm.as_ref()) {
            let names = [name, udid, ident];
            let matched = names.iter().any(|cand| {
                !cand.is_empty() && (*cand == w || &normalize_device_label(cand) == w_norm)
            });
            if !matched {
                continue;
            }
        }

        let tunnel = connection
            .and_then(|c| c.get("tunnelState"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if wanted_trimmed.is_none() && tunnel == "unavailable" {
            continue;
        }

        let transport = connection
            .and_then(|c| c.get("transportType"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let rank = (
            u8::from(tunnel != "connected"),
            u8::from(transport != "wired"),
            name.to_lowercase(),
        );
        matches.push(DevCandidate {
            rank,
            udid: udid.to_string(),
            name: name.to_string(),
        });
    }

    if matches.is_empty() {
        let target_desc = match wanted_trimmed {
            Some(w) => format!("named {w:?}"),
            None => "within reach".to_string(),
        };
        return Err(RunError::Failed(format!(
            "no paired {device_type} ({platform}) device {target_desc}; pair one in Xcode > Devices and Simulators or set DEVICE"
        )));
    }

    matches.sort_by_key(|c| c.rank.clone());
    let chosen = &matches[0];
    Ok(PickedDevice {
        udid: chosen.udid.clone(),
        name: chosen.name.clone(),
    })
}

pub fn find_built_app(
    products_dir: &Path,
    scheme: &str,
    product_name: Option<&str>,
) -> Result<PathBuf, RunError> {
    let expected = product_name.unwrap_or(scheme);
    let direct = products_dir.join(format!("{expected}.app"));
    if direct.is_dir() {
        return Ok(direct);
    }

    if product_name.is_none() {
        if let Ok(entries) = fs::read_dir(products_dir) {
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
            if apps.len() == 1 {
                return Ok(apps.remove(0));
            }
        }
    }

    Err(RunError::Failed(format!(
        "built app not found at {}",
        direct.display()
    )))
}

fn info_plist_candidates(app_path: &Path) -> [PathBuf; 2] {
    [
        app_path.join("Info.plist"),
        app_path.join("Contents/Info.plist"),
    ]
}

pub fn read_bundle_id(app_path: &Path) -> Result<String, RunError> {
    for plist_path in info_plist_candidates(app_path) {
        if plist_path.is_file() {
            if let Some(id) = read_plist_string(&plist_path, "CFBundleIdentifier") {
                return Ok(id);
            }
        }
    }
    Err(RunError::Failed(format!(
        "missing CFBundleIdentifier in {}",
        app_path.display()
    )))
}

pub fn read_bundle_executable(app_path: &Path) -> Result<String, RunError> {
    for plist_path in info_plist_candidates(app_path) {
        if plist_path.is_file() {
            if let Some(exe) = read_plist_string(&plist_path, "CFBundleExecutable") {
                return Ok(exe);
            }
        }
    }
    Err(RunError::Failed(format!(
        "missing CFBundleExecutable in {}",
        app_path.display()
    )))
}

fn resolve_platform_for_target(
    loaded: &LoadedConfig,
    target: RunTarget,
) -> Result<&PlatformConfig, RunError> {
    for key in target.platform_lookup_keys() {
        if let Some(cfg) = loaded.config.platforms.get(*key) {
            if cfg.scheme.as_deref().is_some_and(|s| !s.is_empty()) {
                return Ok(cfg);
            }
            if let Some(reason) = &cfg.disabled_reason {
                return Err(RunError::Failed(reason.clone()));
            }
            return Err(RunError::Failed(format!(
                "platform '{}' has no scheme configured in fusspot.toml.",
                target.as_str()
            )));
        }
    }

    let available: BTreeSet<&String> = loaded.config.platforms.keys().collect();
    let list = if available.is_empty() {
        "none".to_string()
    } else {
        available
            .into_iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(RunError::Failed(format!(
        "target '{}' is not configured in fusspot.toml (configured platforms: {list}).",
        target.as_str()
    )))
}

fn resolve_preferred_simulator<'a>(
    loaded: &'a LoadedConfig,
    plat_cfg: &'a PlatformConfig,
    target: RunTarget,
) -> Option<&'a str> {
    loaded
        .config
        .run
        .simulators
        .get(target.as_str())
        .map(String::as_str)
        .or(plat_cfg.preferred_simulator.as_deref())
        .or_else(|| target.default_preferred_simulator())
}

fn run_pre_build(repo_root: &Path, app: &AppConfig) -> Result<(), RunError> {
    for raw in &app.pre_build {
        println!("Running pre-build step: {raw}");
        let status = Command::new("sh")
            .current_dir(repo_root)
            .args(["-c", raw])
            .status()
            .map_err(|e| RunError::Failed(format!("pre_build command '{raw}' failed: {e}")))?;
        if !status.success() {
            return Err(RunError::Failed(format!(
                "pre_build command '{raw}' exited with {status}"
            )));
        }
    }
    Ok(())
}

fn query_simctl_devices_json() -> Result<String, RunError> {
    let output = Command::new("xcrun")
        .args(["simctl", "list", "devices", "available", "--json"])
        .output()
        .map_err(|e| RunError::Failed(format!("failed to run xcrun simctl: {e}")))?;
    if !output.status.success() {
        return Err(RunError::Failed(format!(
            "xcrun simctl list devices failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn query_devicectl_devices_json() -> Result<String, RunError> {
    let tmp = NamedTempFile::new()
        .map_err(|e| RunError::Failed(format!("failed to create temp file for devicectl: {e}")))?;
    let path = tmp.path().to_path_buf();
    let output = Command::new("xcrun")
        .args(["devicectl", "list", "devices", "--json-output"])
        .arg(&path)
        .output()
        .map_err(|e| RunError::Failed(format!("failed to run xcrun devicectl: {e}")))?;
    if !output.status.success() {
        return Err(RunError::Failed(format!(
            "xcrun devicectl list devices failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    fs::read_to_string(&path)
        .map_err(|e| RunError::Failed(format!("failed to read devicectl output: {e}")))
}

#[allow(clippy::too_many_arguments)]
fn xcodebuild_build(
    repo_root: &Path,
    project_path: &Path,
    scheme: &str,
    configuration: &str,
    destination: &str,
    derived_data: &Path,
    build_flags: &[String],
    extra_flags: &[&str],
) -> Result<(), RunError> {
    let status = Command::new("xcodebuild")
        .current_dir(repo_root)
        .arg("-project")
        .arg(project_path)
        .arg("-scheme")
        .arg(scheme)
        .arg("-configuration")
        .arg(configuration)
        .arg("-destination")
        .arg(destination)
        .arg("-derivedDataPath")
        .arg(derived_data)
        .args(build_flags)
        .args(extra_flags)
        .arg("ENABLE_CODE_COVERAGE=NO")
        .arg("build")
        .status()
        .map_err(|e| RunError::Failed(format!("failed to run xcodebuild: {e}")))?;
    if !status.success() {
        return Err(RunError::Failed(format!(
            "xcodebuild build failed (exit {status})"
        )));
    }
    Ok(())
}

fn open_simulator_viewer(udid: &str, name: &str) {
    if let Some(dev_dir) = xcode_select_path() {
        if let Some(device_hub) = dev_dir
            .parent()
            .map(|p| p.join("Applications/DeviceHub.app"))
        {
            if device_hub.exists() {
                let _ = Command::new("open").arg("-a").arg(&device_hub).status();
                return;
            }
        }
        let sim_app = dev_dir.join("Applications/Simulator.app");
        if sim_app.exists() {
            let _ = Command::new("open")
                .arg("-a")
                .arg(&sim_app)
                .args(["--args", "-CurrentDeviceUDID", udid])
                .status();
            return;
        }
    }

    if Command::new("open")
        .args(["-b", "com.apple.dt.Devices"])
        .status()
        .is_ok_and(|s| s.success())
    {
        return;
    }

    if Command::new("open")
        .args([
            "-b",
            "com.apple.iphonesimulator",
            "--args",
            "-CurrentDeviceUDID",
            udid,
        ])
        .status()
        .is_ok_and(|s| s.success())
    {
        return;
    }

    eprintln!(
        "note: Simulator viewer not found; the app runs on {name} ({udid}) without a window."
    );
}

fn quit_running_mac_apps(bundle_id: &str) -> Result<(), RunError> {
    let script = r#"
ObjC.import('AppKit');
ObjC.import('Foundation');
ObjC.import('stdlib');
function run(argv) {
  const bundleID = argv[0];
  const apps = $.NSRunningApplication.runningApplicationsWithBundleIdentifier(bundleID);
  const count = apps.count;
  if (count === 0) return;
  for (let i = 0; i < count; i++) {
    apps.objectAtIndex(i).terminate();
  }
  const deadline = Date.now() + 10000;
  while (Date.now() < deadline) {
    let allDead = true;
    for (let i = 0; i < count; i++) {
      if (!apps.objectAtIndex(i).terminated) {
        allDead = false;
        break;
      }
    }
    if (allDead) return;
    $.NSThread.sleepForTimeInterval(0.1);
  }
  $.exit(1);
}
"#;

    let output = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", script, bundle_id])
        .output()
        .map_err(|e| RunError::Failed(format!("failed to invoke osascript: {e}")))?;

    if !output.status.success() {
        return Err(RunError::Failed(
            "an existing app did not quit; close it before running again".to_string(),
        ));
    }
    Ok(())
}

struct SimTerminateGuard {
    udid: String,
    bundle_id: String,
}

impl Drop for SimTerminateGuard {
    fn drop(&mut self) {
        let _ = Command::new("xcrun")
            .args(["simctl", "terminate", &self.udid, &self.bundle_id])
            .output();
    }
}

pub fn run_app(loaded: &LoadedConfig, opts: RunOptions) -> Result<(), RunError> {
    let app = loaded.require_app()?;
    let plat_cfg = resolve_platform_for_target(loaded, opts.target)?;
    let scheme = plat_cfg.scheme.as_deref().unwrap_or("");
    let configuration = opts
        .configuration
        .as_deref()
        .unwrap_or(&loaded.config.run.configuration);
    let derived_data = loaded.resolve_path(&loaded.config.run.derived_data);
    let project_path = loaded.resolve_path(&app.project);
    let build_flags = loaded.config.run.effective_build_flags(app);

    let mut combined_app_args = opts
        .launch_args
        .as_deref()
        .map(split_launch_args)
        .unwrap_or_default();
    combined_app_args.extend(opts.app_args.clone());

    if opts.target == RunTarget::Mac {
        if opts.device {
            return Err(RunError::Failed(
                "--device is only valid for iPhone, iPad, Apple TV, or Apple Watch targets"
                    .to_string(),
            ));
        }
        let launch_mode = if opts.open_app {
            MacLaunchMode::Open
        } else {
            loaded.config.run.mac_launch
        };

        if opts.dry_run {
            let mode_str = match launch_mode {
                MacLaunchMode::Exec => "exec",
                MacLaunchMode::Open => "open",
            };
            println!(
                "Dry run: mac ({configuration}) scheme={scheme}, destination=platform=macOS, derivedData={}, launch={mode_str}",
                derived_data.display()
            );
            for cmd in &app.pre_build {
                println!("  pre_build: {cmd}");
            }
            return Ok(());
        }

        run_pre_build(&loaded.repo_root, app)?;
        println!("Building {scheme} ({configuration}) for macOS...");
        xcodebuild_build(
            &loaded.repo_root,
            &project_path,
            scheme,
            configuration,
            "platform=macOS",
            &derived_data,
            &build_flags,
            &[],
        )?;
        if opts.build_only {
            return Ok(());
        }

        let products_dir = derived_data
            .join("Build/Products")
            .join(opts.target.products_subdir(configuration, false));
        let app_path = find_built_app(&products_dir, scheme, plat_cfg.product_name.as_deref())?;
        let physical_app = fs::canonicalize(&app_path).unwrap_or(app_path);

        if launch_mode == MacLaunchMode::Open {
            println!("Opening {}...", physical_app.display());
            let mut cmd = Command::new("open");
            cmd.arg(&physical_app);
            if !combined_app_args.is_empty() {
                cmd.arg("--args").args(&combined_app_args);
            }
            let status = cmd
                .status()
                .map_err(|e| RunError::Failed(format!("failed to run open: {e}")))?;
            if !status.success() {
                return Err(RunError::Failed(format!("open failed (exit {status})")));
            }
            return Ok(());
        }

        let bundle_id = read_bundle_id(&physical_app)?;
        let executable = read_bundle_executable(&physical_app)?;
        quit_running_mac_apps(&bundle_id)?;

        let lsregister = Path::new(
            "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
        );
        if lsregister.is_file() {
            let _ = Command::new(lsregister)
                .arg("-f")
                .arg(&physical_app)
                .status();
        }

        let exe_path = physical_app.join("Contents/MacOS").join(executable);
        println!("Launching {}...", physical_app.display());
        let err = Command::new(&exe_path).args(&combined_app_args).exec();
        return Err(RunError::Failed(format!(
            "failed to exec {}: {err}",
            exe_path.display()
        )));
    }

    if opts.device {
        let (dc_platform, dc_type) = opts.target.devicectl_platform_and_type();
        let dev_json = query_devicectl_devices_json()?;
        let picked = pick_device(&dev_json, dc_platform, dc_type, opts.device_name.as_deref())?;
        let destination = format!("platform={dc_platform},id={}", picked.udid);

        if opts.dry_run {
            println!(
                "Dry run: {} device ({configuration}) scheme={scheme}, device={} ({}), destination={destination}, derivedData={}",
                opts.target.as_str(),
                picked.name,
                picked.udid,
                derived_data.display()
            );
            for cmd in &app.pre_build {
                println!("  pre_build: {cmd}");
            }
            return Ok(());
        }

        run_pre_build(&loaded.repo_root, app)?;
        println!(
            "Building {scheme} ({configuration}) for {} ({})...",
            picked.name, picked.udid
        );
        xcodebuild_build(
            &loaded.repo_root,
            &project_path,
            scheme,
            configuration,
            &destination,
            &derived_data,
            &build_flags,
            &["-allowProvisioningUpdates"],
        )?;
        if opts.build_only {
            return Ok(());
        }

        let products_dir = derived_data
            .join("Build/Products")
            .join(opts.target.products_subdir(configuration, true));
        let app_path = find_built_app(&products_dir, scheme, plat_cfg.product_name.as_deref())?;
        let bundle_id = read_bundle_id(&app_path)?;

        println!("Installing {bundle_id} on {}...", picked.name);
        let install_status = Command::new("xcrun")
            .args([
                "devicectl",
                "device",
                "install",
                "app",
                "--device",
                &picked.udid,
            ])
            .arg(&app_path)
            .status()
            .map_err(|e| RunError::Failed(format!("failed to run devicectl install: {e}")))?;
        if !install_status.success() {
            return Err(RunError::Failed(format!(
                "xcrun devicectl device install app failed (exit {install_status})"
            )));
        }

        println!("Launching {bundle_id} on {}...", picked.name);
        let mut launch_cmd = Command::new("xcrun");
        launch_cmd.args([
            "devicectl",
            "device",
            "process",
            "launch",
            "--device",
            &picked.udid,
            "--terminate-existing",
            "--console",
            &bundle_id,
        ]);
        if !combined_app_args.is_empty() {
            launch_cmd.arg("--").args(&combined_app_args);
        }
        let launch_status = launch_cmd
            .status()
            .map_err(|e| RunError::Failed(format!("failed to run devicectl launch: {e}")))?;
        if !launch_status.success() {
            return Err(RunError::Failed(format!(
                "xcrun devicectl device process launch failed (exit {launch_status})"
            )));
        }
        return Ok(());
    }

    // Simulator path
    let family = opts.target.sim_family();
    if opts.build_only && opts.generic {
        let destination = format!("generic/platform={family} Simulator");
        if opts.dry_run {
            println!(
                "Dry run: {} generic simulator build ({configuration}) scheme={scheme}, destination={destination}, derivedData={}",
                opts.target.as_str(),
                derived_data.display()
            );
            for cmd in &app.pre_build {
                println!("  pre_build: {cmd}");
            }
            return Ok(());
        }
        run_pre_build(&loaded.repo_root, app)?;
        println!("Building {scheme} ({configuration}) for {family} Simulator...");
        return xcodebuild_build(
            &loaded.repo_root,
            &project_path,
            scheme,
            configuration,
            &destination,
            &derived_data,
            &build_flags,
            &[],
        );
    }

    let min_ver = match plat_cfg.min_runtime.as_deref() {
        Some(raw) => parse_min_runtime(raw)?,
        None => (0, 0),
    };
    let preferred = resolve_preferred_simulator(loaded, plat_cfg, opts.target);
    let sim_json = query_simctl_devices_json()?;
    let picked = pick_simulator(
        &sim_json,
        family,
        opts.target.sim_device_kind(),
        preferred,
        min_ver,
        opts.simulator.as_deref(),
    )?;
    let destination = format!("platform={family} Simulator,id={}", picked.udid);

    if opts.dry_run {
        println!(
            "Dry run: {} simulator ({configuration}) scheme={scheme}, simulator={} ({}), destination={destination}, derivedData={}",
            opts.target.as_str(),
            picked.name,
            picked.udid,
            derived_data.display()
        );
        for cmd in &app.pre_build {
            println!("  pre_build: {cmd}");
        }
        return Ok(());
    }

    run_pre_build(&loaded.repo_root, app)?;
    println!(
        "Building {scheme} ({configuration}) for {} ({})...",
        picked.name, picked.udid
    );
    xcodebuild_build(
        &loaded.repo_root,
        &project_path,
        scheme,
        configuration,
        &destination,
        &derived_data,
        &build_flags,
        &[],
    )?;
    if opts.build_only {
        return Ok(());
    }

    let products_dir = derived_data
        .join("Build/Products")
        .join(opts.target.products_subdir(configuration, false));
    let app_path = find_built_app(&products_dir, scheme, plat_cfg.product_name.as_deref())?;
    let bundle_id = read_bundle_id(&app_path)?;

    let _ = Command::new("xcrun")
        .args(["simctl", "boot", &picked.udid])
        .output();
    let boot_status = Command::new("xcrun")
        .args(["simctl", "bootstatus", &picked.udid, "-b"])
        .status()
        .map_err(|e| RunError::Failed(format!("failed to run xcrun simctl bootstatus: {e}")))?;
    if !boot_status.success() {
        return Err(RunError::Failed(format!(
            "xcrun simctl bootstatus failed (exit {boot_status})"
        )));
    }

    open_simulator_viewer(&picked.udid, &picked.name);

    println!("Installing {bundle_id} on {}...", picked.name);
    let install_status = Command::new("xcrun")
        .args(["simctl", "install", &picked.udid])
        .arg(&app_path)
        .status()
        .map_err(|e| RunError::Failed(format!("failed to run xcrun simctl install: {e}")))?;
    if !install_status.success() {
        return Err(RunError::Failed(format!(
            "xcrun simctl install failed (exit {install_status})"
        )));
    }

    let term_udid = picked.udid.clone();
    let term_bundle = bundle_id.clone();
    let _ = ctrlc::set_handler(move || {
        let _ = Command::new("xcrun")
            .args(["simctl", "terminate", &term_udid, &term_bundle])
            .output();
        std::process::exit(130);
    });

    let _guard = SimTerminateGuard {
        udid: picked.udid.clone(),
        bundle_id: bundle_id.clone(),
    };

    println!("Launching {bundle_id}...");
    let mut child = Command::new("xcrun")
        .args([
            "simctl",
            "launch",
            "--console-pty",
            "--terminate-running-process",
            &picked.udid,
            &bundle_id,
        ])
        .args(&combined_app_args)
        .spawn()
        .map_err(|e| RunError::Failed(format!("failed to run xcrun simctl launch: {e}")))?;
    let status = child
        .wait()
        .map_err(|e| RunError::Failed(format!("failed while waiting on simctl launch: {e}")))?;
    if !status.success() {
        return Err(RunError::Failed(format!(
            "xcrun simctl launch failed (exit {status})"
        )));
    }
    Ok(())
}

pub fn test_app(loaded: &LoadedConfig, opts: TestOptions) -> Result<(), RunError> {
    let app = loaded.require_app()?;
    let plat_cfg = resolve_platform_for_target(loaded, opts.target)?;
    let scheme = plat_cfg.scheme.as_deref().unwrap_or("");
    let derived_data = loaded.resolve_path(&loaded.config.run.derived_data);
    let project_path = loaded.resolve_path(&app.project);
    let build_flags = loaded.config.run.effective_build_flags(app);
    let test_timeout = resolve_test_timeout(opts.timeout, loaded.config.run.test_timeout);
    let (_, injected_timeout) = resolve_timeout_flags(&build_flags, &opts.extra_args, test_timeout);

    let (destination, label) = if opts.target == RunTarget::Mac {
        ("platform=macOS".to_string(), "macOS".to_string())
    } else {
        let family = opts.target.sim_family();
        let min_ver = match plat_cfg.min_runtime.as_deref() {
            Some(raw) => parse_min_runtime(raw)?,
            None => (0, 0),
        };
        let preferred = resolve_preferred_simulator(loaded, plat_cfg, opts.target);
        let sim_json = query_simctl_devices_json()?;
        let picked = pick_simulator(
            &sim_json,
            family,
            opts.target.sim_device_kind(),
            preferred,
            min_ver,
            opts.simulator.as_deref(),
        )?;
        (
            format!("platform={family} Simulator,id={}", picked.udid),
            format!("{} ({})", picked.name, picked.udid),
        )
    };

    if opts.dry_run {
        match injected_timeout {
            Some(secs) => println!(
                "Dry run: test {} scheme={scheme}, destination={destination}, derivedData={}, timeout={secs}s",
                opts.target.as_str(),
                derived_data.display()
            ),
            None => println!(
                "Dry run: test {} scheme={scheme}, destination={destination}, derivedData={}",
                opts.target.as_str(),
                derived_data.display()
            ),
        }
        for cmd in &app.pre_build {
            println!("  pre_build: {cmd}");
        }
        return Ok(());
    }

    run_pre_build(&loaded.repo_root, app)?;
    match injected_timeout {
        Some(secs) => println!("Testing {scheme} on {label} (timeout: {secs}s)..."),
        None => println!("Testing {scheme} on {label}..."),
    }
    let xcodebuild_args = build_xcodebuild_test_args(
        &project_path,
        scheme,
        &destination,
        &derived_data,
        &build_flags,
        test_timeout,
        &opts.extra_args,
    );
    let status = Command::new("xcodebuild")
        .current_dir(&loaded.repo_root)
        .args(&xcodebuild_args)
        .status()
        .map_err(|e| RunError::Failed(format!("failed to run xcodebuild test: {e}")))?;
    if !status.success() {
        return Err(RunError::Failed(format!(
            "xcodebuild test failed (exit {status})"
        )));
    }
    Ok(())
}
