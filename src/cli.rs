use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};

use crate::app_check::{self, AppCheckError, AppCheckOptions};
use crate::archive::{
    run_release, run_testflight_only, split_platform_tokens, ReleaseOptions,
    TestFlightCommandOptions,
};
use crate::asc::offer_codes::{
    export_offer_codes, generate_offer_codes, list_offer_codes, OfferCodesExportOptions,
    OfferCodesGenerateOptions, OfferCodesListOptions,
};
use crate::asc::release_version::{release_version, ReleaseVersionOptions};
use crate::asc::submit::{
    submit_event, submit_nomination, submit_version, SubmitEventOptions, SubmitNominationOptions,
    SubmitVersionOptions,
};
use crate::asc::{AscClient, AscCredentials};
use crate::catalog::{self, CatalogError};
use crate::config::{
    discover_config, discover_config_from, ChecksConfig, ConfigError, LoadedConfig, CONFIG_FILENAME,
};
use crate::init::{init_repo, InitError, InitOptions};
use crate::metadata::lint::{lint_fields, lint_markdown, print_lint_results};
use crate::metadata::parser::{
    normalize_locales, normalize_platforms, parse_store_docs, MetadataError,
};
use crate::metadata::sync::{dump_docs_json, run_diff_or_sync, MetadataAction, RealHelmRunner};
use crate::run::{run_app, test_app, RunOptions, RunTarget, TestOptions};
use crate::update::{run_update, GitHubTransport, UpdateError, UpdateOptions, UpdateOutcome};
use crate::xcode::{resolve_gm_xcode, XcodeResolveOptions};

#[derive(Debug, Parser)]
#[command(
    name = "fuss",
    bin_name = "fuss",
    version,
    about = "Fussy release safeguards, App Store Connect metadata tools, and TestFlight automation"
)]
pub struct Cli {
    /// Path to fusspot.toml (auto-discovered walking upward from the working directory when omitted)
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Initialize a repository with a fusspot.toml configuration
    Init(InitArgs),
    /// Verify or auto-select a public (GM) Xcode and print its DEVELOPER_DIR
    CheckXcode(CheckXcodeArgs),
    /// Verify a .xcstrings catalog against project.pbxproj knownRegions
    CheckCatalog(CheckCatalogArgs),
    /// Inspect app Swift sources for missing release safeguards (review prompt, redeem code)
    CheckApp(CheckAppArgs),
    /// Archive, verify, upload, and distribute a release to TestFlight
    Release(ReleaseArgs),
    /// Build, install, and launch the app on macOS, a Simulator, or a paired device
    Run(RunArgs),
    /// Run xcodebuild tests on macOS or a Simulator
    Test(TestArgs),
    /// Finish TestFlight distribution for a build already uploaded to App Store Connect
    Testflight(TestflightArgs),
    /// Submit an App Store version, In-App Event, or Featuring Nomination for review via helm-asc
    Submit(SubmitCommand),
    /// Release version(s) in PENDING_DEVELOPER_RELEASE directly via the App Store Connect API
    ReleaseVersion(ReleaseVersionArgs),
    /// List, generate, or export one-time IAP offer codes via helm-asc
    OfferCodes(OfferCodesCommand),
    /// Lint, diff, sync, or dump App Store Connect metadata docs
    Metadata(MetadataCommand),
    /// Update fuss to the latest (or specified) GitHub Release
    Update(UpdateArgs),
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Specific release tag or version to install (e.g. v0.2.0 or 0.2.0; defaults to latest)
    #[arg(long, value_name = "TAG")]
    pub version: Option<String>,
    /// Check whether a newer release is available without installing
    #[arg(long)]
    pub check: bool,
    /// Reinstall even if already on the target version
    #[arg(long)]
    pub force: bool,
    /// Print the update plan without downloading or replacing any binary (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Repository directory to initialize (defaults to current working directory)
    pub dir: Option<PathBuf>,
    /// Bundle identifier (auto-detected from Xcode project / XcodeGen spec when omitted)
    #[arg(long)]
    pub bundle_id: Option<String>,
    /// Apple Developer Team ID (auto-detected when omitted)
    #[arg(long)]
    pub team_id: Option<String>,
    /// App Store Connect app ID
    #[arg(long)]
    pub asc_app_id: Option<String>,
    /// Path to .xcodeproj (auto-detected when omitted)
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// Scheme name to use across platforms (auto-detected when omitted)
    #[arg(long)]
    pub scheme: Option<String>,
    /// Target platform (mac, ios, tv, or watch); repeatable
    #[arg(long = "platform")]
    pub platform_list: Vec<String>,
    /// Space- or comma-separated platforms (e.g. "mac ios")
    #[arg(long)]
    pub platforms: Option<String>,
    /// Default per-test execution timeout in seconds for [run].test_timeout (default: 600; 0 disables)
    #[arg(long, value_name = "SECONDS")]
    pub test_timeout: Option<u64>,
    /// Overwrite an existing fusspot.toml
    #[arg(long)]
    pub force: bool,
    /// Print the generated fusspot.toml to stdout without writing a file (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Target platform (mac, iphone, ipad, tv, or watch)
    pub target: RunTarget,
    /// Deploy to a paired physical device instead of a Simulator
    #[arg(long)]
    pub device: bool,
    /// Paired physical device name or UDID (defaults to first reachable paired device)
    #[arg(long, env = "DEVICE")]
    pub device_name: Option<String>,
    /// Simulator name or UDID (defaults to booted or preferred device)
    #[arg(long, env = "SIMULATOR")]
    pub simulator: Option<String>,
    /// Build configuration (defaults to [run].configuration or Debug)
    #[arg(long)]
    pub configuration: Option<String>,
    /// Build without installing or launching
    #[arg(long)]
    pub build_only: bool,
    /// With --build-only on a simulator target, build for generic/platform=<Family> Simulator
    #[arg(long)]
    pub generic: bool,
    /// On macOS, launch via `open` instead of quitting/registering/exec'ing the binary
    #[arg(long)]
    pub open_app: bool,
    /// Print the build/launch plan without modifying files or calling xcodebuild (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
    /// Extra arguments string passed to the launched app (split like shell tokens)
    #[arg(long, env = "LAUNCH_ARGS")]
    pub launch_args: Option<String>,
    /// Trailing arguments passed directly to the launched app (after --)
    #[arg(last = true)]
    pub app_args: Vec<String>,
}

#[derive(Debug, Args)]
pub struct TestArgs {
    /// Target platform (mac, iphone, ipad, tv, or watch)
    pub target: RunTarget,
    /// Simulator name or UDID (defaults to booted or preferred device)
    #[arg(long, env = "SIMULATOR")]
    pub simulator: Option<String>,
    /// Per-test execution timeout in seconds (defaults to [run].test_timeout or 600; 0 disables; also reads TEST_TIMEOUT)
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,
    /// Print the test plan without running xcodebuild (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
    /// Extra arguments forwarded to xcodebuild test (after --)
    #[arg(last = true)]
    pub extra_args: Vec<String>,
}

#[derive(Debug, Args)]
pub struct CheckXcodeArgs {
    /// Allow Beta/seed Xcode (also reads ALLOW_BETA_XCODE=1)
    #[arg(long)]
    pub allow_beta_xcode: bool,
    /// Directory containing Xcode*.app bundles (default: /Applications)
    #[arg(long, env = "XCODE_SEARCH_ROOT")]
    pub search_root: Option<PathBuf>,
    /// Override active xcode-select -p path (for testing)
    #[arg(long, env = "XCODE_ACTIVE_DIR")]
    pub active_dir: Option<PathBuf>,
    /// Explicit DEVELOPER_DIR to validate instead of auto-selecting
    #[arg(long, env = "DEVELOPER_DIR")]
    pub developer_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct CheckCatalogArgs {
    /// Path to Localizable.xcstrings (defaults to [checks].string_catalog in fusspot.toml)
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Path to project.pbxproj (defaults to [checks].pbxproj or <app.project>/project.pbxproj)
    #[arg(long)]
    pub project: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct CheckAppArgs {
    /// Repository directory to inspect (defaults to fusspot.toml root or current directory)
    pub dir: Option<PathBuf>,
    /// Target platforms to check (repeatable, or set PLATFORMS="mac ios")
    #[arg(long = "platform")]
    pub platform_list: Vec<String>,
    /// Space- or comma-separated platforms (e.g. "mac ios")
    #[arg(long, env = "PLATFORMS")]
    pub platforms: Option<String>,
    /// Skip the in-app review request check
    #[arg(long)]
    pub skip_review_prompt: bool,
    /// Skip the in-app redeem code check
    #[arg(long)]
    pub skip_redeem_code: bool,
}

#[derive(Debug, Args)]
pub struct ReleaseArgs {
    /// Target platforms (repeatable, or set PLATFORMS="mac ios")
    #[arg(long = "platform")]
    pub platform_list: Vec<String>,
    /// Space- or comma-separated platforms (e.g. "mac ios")
    #[arg(long, env = "PLATFORMS")]
    pub platforms: Option<String>,
    /// Allow releasing with uncommitted git changes (also reads ALLOW_DIRTY=1)
    #[arg(long)]
    pub allow_dirty: bool,
    /// Allow archiving with a Beta Xcode (also reads ALLOW_BETA_XCODE=1)
    #[arg(long)]
    pub allow_beta_xcode: bool,
    /// Allow releasing despite app inspection warnings without prompting (also reads ALLOW_APP_WARNINGS=1)
    #[arg(long)]
    pub allow_app_warnings: bool,
    /// External TestFlight beta group name (default from fusspot.toml or "Public Beta")
    #[arg(long, env = "BETA_GROUP")]
    pub beta_group: Option<String>,
    /// What to Test text for TestFlight testers
    #[arg(long, env = "WHAT_TO_TEST")]
    pub what_to_test: Option<String>,
    /// Print the release plan without modifying files or calling xcodebuild (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
    /// Build and verify archives without exporting/uploading or distributing
    #[arg(long)]
    pub skip_upload: bool,
    /// Export/upload builds without waiting for TestFlight processing or submitting for review
    #[arg(long)]
    pub skip_distribute: bool,
}

#[derive(Debug, Args)]
pub struct TestflightArgs {
    /// Build number already uploaded to App Store Connect
    pub build: u64,
    /// Marketing version string (defaults to reading from the Xcode project / XcodeGen spec)
    #[arg(long, env = "VERSION")]
    pub version: Option<String>,
    /// Target platforms (repeatable, or set PLATFORMS="mac ios")
    #[arg(long = "platform")]
    pub platform_list: Vec<String>,
    /// Space- or comma-separated platforms (e.g. "mac ios")
    #[arg(long, env = "PLATFORMS")]
    pub platforms: Option<String>,
    /// External TestFlight beta group name
    #[arg(long, env = "BETA_GROUP")]
    pub beta_group: Option<String>,
    /// What to Test text for TestFlight testers
    #[arg(long, env = "WHAT_TO_TEST")]
    pub what_to_test: Option<String>,
}

#[derive(Debug, Args)]
pub struct SubmitCommand {
    #[command(subcommand)]
    pub action: SubmitSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum SubmitSubcommand {
    /// Submit one or more editable App Store versions for review
    Version(SubmitVersionArgs),
    /// Submit a ready In-App Event for App Review
    Event(SubmitEventArgs),
    /// Submit a Featuring Nomination draft
    Nomination(SubmitNominationArgs),
}

#[derive(Debug, Args)]
pub struct SubmitVersionArgs {
    /// App Store Connect app ID (defaults to ASC_APP_ID or [app].asc_app_id)
    #[arg(long, env = "ASC_APP_ID")]
    pub app_id: Option<String>,
    /// Target platform (mac, ios, or tv); repeatable
    #[arg(long = "platform")]
    pub platform_list: Vec<String>,
    /// Space- or comma-separated platforms (e.g. "mac ios")
    #[arg(long, env = "PLATFORMS")]
    pub platforms: Option<String>,
    /// Target ASC version string (e.g. "1.2")
    #[arg(long, env = "VERSION")]
    pub version: Option<String>,
    /// Optional In-App Event ID to attach to the same submission
    #[arg(long)]
    pub attach_event: Option<String>,
    /// Preview submission without mutating App Store Connect (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
    /// Execute live submission (without --yes, defaults to dry-run)
    #[arg(long)]
    pub yes: bool,
    /// Emit structured JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SubmitEventArgs {
    /// In-App Event ID
    pub event_id: String,
    /// App Store Connect app ID (defaults to ASC_APP_ID or [app].asc_app_id)
    #[arg(long, env = "ASC_APP_ID")]
    pub app_id: Option<String>,
    /// Platform for the review submission (ios or mac; default: ios)
    #[arg(long, default_value = "ios")]
    pub platform: String,
    /// Preview submission without mutating App Store Connect (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
    /// Execute live submission (without --yes, defaults to dry-run)
    #[arg(long)]
    pub yes: bool,
    /// Emit structured JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SubmitNominationArgs {
    /// Featuring Nomination ID
    pub nomination_id: String,
    /// App Store Connect app ID (defaults to ASC_APP_ID or [app].asc_app_id)
    #[arg(long, env = "ASC_APP_ID")]
    pub app_id: Option<String>,
    /// Preview submission without mutating App Store Connect (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
    /// Execute live submission (without --yes, defaults to dry-run)
    #[arg(long)]
    pub yes: bool,
    /// Emit structured JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReleaseVersionArgs {
    /// App Store Connect app ID (defaults to ASC_APP_ID or [app].asc_app_id)
    #[arg(long, env = "ASC_APP_ID")]
    pub app_id: Option<String>,
    /// Target platform (mac, ios, or tv); repeatable
    #[arg(long = "platform")]
    pub platform_list: Vec<String>,
    /// Space- or comma-separated platforms (e.g. "mac ios")
    #[arg(long, env = "PLATFORMS")]
    pub platforms: Option<String>,
    /// Target ASC version string (e.g. "1.2")
    #[arg(long, env = "VERSION")]
    pub version: Option<String>,
    /// Preview release request without mutating App Store Connect (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
    /// Execute live release request (without --yes, defaults to dry-run)
    #[arg(long)]
    pub yes: bool,
    /// Emit structured JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct OfferCodesCommand {
    #[command(subcommand)]
    pub action: OfferCodesSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum OfferCodesSubcommand {
    /// List offer code configurations for an in-app purchase
    List(OfferCodesListArgs),
    /// Generate one-time offer codes (and optionally export CSV)
    Generate(OfferCodesGenerateArgs),
    /// Export an existing one-time code batch to CSV
    Export(OfferCodesExportArgs),
}

#[derive(Debug, Args)]
pub struct OfferCodesListArgs {
    /// App Store Connect app ID (defaults to ASC_APP_ID or [app].asc_app_id)
    #[arg(long, env = "ASC_APP_ID")]
    pub app_id: Option<String>,
    /// In-App Purchase ID (auto-selected when the app has exactly one IAP)
    #[arg(long)]
    pub iap_id: Option<String>,
    /// Emit structured JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct OfferCodesGenerateArgs {
    /// In-App Purchase ID
    #[arg(long)]
    pub iap_id: String,
    /// Offer code configuration ID
    #[arg(long)]
    pub offer_code_id: String,
    /// Number of one-time codes to generate
    #[arg(long)]
    pub count: u32,
    /// Expiration date (YYYY-MM-DD)
    #[arg(long)]
    pub expiration_date: String,
    /// Environment: production or sandbox (default: production)
    #[arg(long, default_value = "production")]
    pub environment: String,
    /// Optional CSV output path to export generated codes immediately
    #[arg(long)]
    pub export_csv: Option<PathBuf>,
    /// Include Apple redeem links in exported CSV
    #[arg(long)]
    pub include_redeem_links: bool,
    /// Preview generation without mutating App Store Connect (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
    /// Execute live code generation (without --yes, defaults to dry-run)
    #[arg(long)]
    pub yes: bool,
    /// Emit structured JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct OfferCodesExportArgs {
    /// In-App Purchase ID
    #[arg(long)]
    pub iap_id: String,
    /// Offer code configuration ID
    #[arg(long)]
    pub offer_code_id: String,
    /// One-time code batch ID
    #[arg(long)]
    pub batch_id: String,
    /// Output CSV file path
    #[arg(long)]
    pub path: PathBuf,
    /// Include Apple redeem links in exported CSV
    #[arg(long)]
    pub include_redeem_links: bool,
    /// Emit structured JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct MetadataCommand {
    #[command(subcommand)]
    pub action: MetadataSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum MetadataSubcommand {
    /// Lint STORE-LISTING.md or direct App Store field values
    Lint(MetadataLintArgs),
    /// Compare local metadata docs against live App Store Connect via helm-asc
    Diff(MetadataSyncArgs),
    /// Push local metadata doc changes to editable App Store Connect versions via helm-asc
    Sync(MetadataSyncArgs),
    /// Print parsed store listing metadata as JSON
    Dump(MetadataDumpArgs),
}

#[derive(Debug, Args)]
pub struct MetadataLintArgs {
    /// Path to STORE-LISTING.md (falls back to [store].listing in fusspot.toml)
    pub file: Option<PathBuf>,
    /// Direct Title string to lint
    #[arg(long)]
    pub title: Option<String>,
    /// Direct Subtitle string to lint
    #[arg(long)]
    pub subtitle: Option<String>,
    /// Direct comma-separated Keywords string to lint
    #[arg(long)]
    pub keywords: Option<String>,
    /// Optional Promotional Text string to lint
    #[arg(long)]
    pub promo: Option<String>,
    /// Locale for direct CLI linting
    #[arg(long, default_value = "en-US")]
    pub locale: String,
    /// Treat warnings as failures
    #[arg(long)]
    pub strict: bool,
}

#[derive(Debug, Args)]
pub struct MetadataSyncArgs {
    /// Path to STORE-LISTING.md (defaults to [store].listing or Docs/STORE-LISTING.md)
    #[arg(long)]
    pub store_listing: Option<PathBuf>,
    /// Path to SUBMISSION.md (defaults to [store].submission or Docs/SUBMISSION.md)
    #[arg(long)]
    pub submission: Option<PathBuf>,
    /// App Store Connect app ID (defaults to ASC_APP_ID or [app].asc_app_id)
    #[arg(long, env = "ASC_APP_ID")]
    pub app_id: Option<String>,
    /// Target platform (mac, ios, or tv); repeatable
    #[arg(long = "platform")]
    pub platform_list: Vec<String>,
    /// Space- or comma-separated platforms (e.g. "mac ios")
    #[arg(long, env = "PLATFORMS")]
    pub platforms: Option<String>,
    /// Target locale (e.g. en-US); repeatable
    #[arg(long = "locale")]
    pub locale_list: Vec<String>,
    /// Space- or comma-separated locales (e.g. "en-US es-MX")
    #[arg(long, env = "LOCALES")]
    pub locales: Option<String>,
    /// Target ASC version string (e.g. "1.1")
    #[arg(long, env = "VERSION")]
    pub version: Option<String>,
    /// Plan writes without mutating App Store Connect (also reads DRY_RUN=1)
    #[arg(long)]
    pub dry_run: bool,
    /// Exit 1 if drift or required ASC asset errors are found (also reads CHECK=1)
    #[arg(long)]
    pub check: bool,
    /// Exit 1 on drift, asset errors, or ASC readiness warnings
    #[arg(long)]
    pub strict: bool,
    /// Skip live ASC screenshot, preview video, build, and URL readiness checks during diff
    #[arg(long)]
    pub skip_assets: bool,
}

#[derive(Debug, Args)]
pub struct MetadataDumpArgs {
    /// Path to STORE-LISTING.md (defaults to [store].listing or Docs/STORE-LISTING.md)
    #[arg(long)]
    pub store_listing: Option<PathBuf>,
    /// Path to SUBMISSION.md (defaults to [store].submission or Docs/SUBMISSION.md)
    #[arg(long)]
    pub submission: Option<PathBuf>,
    /// Target platform (mac, ios, or tv); repeatable
    #[arg(long = "platform")]
    pub platform_list: Vec<String>,
    /// Space- or comma-separated platforms (e.g. "mac ios")
    #[arg(long, env = "PLATFORMS")]
    pub platforms: Option<String>,
    /// Target locale (e.g. en-US); repeatable
    #[arg(long = "locale")]
    pub locale_list: Vec<String>,
    /// Space- or comma-separated locales (e.g. "en-US es-MX")
    #[arg(long, env = "LOCALES")]
    pub locales: Option<String>,
    /// Target ASC version string (e.g. "1.1")
    #[arg(long, env = "VERSION")]
    pub version: Option<String>,
}

fn env_truthy(name: &str) -> bool {
    let Ok(val) = std::env::var(name) else {
        return false;
    };
    let trimmed = val.trim().to_ascii_lowercase();
    matches!(trimmed.as_str(), "1" | "true" | "yes" | "y" | "on")
}

fn env_u64(name: &str) -> Result<Option<u64>, String> {
    let Ok(val) = std::env::var(name) else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed.parse::<u64>().map(Some).map_err(|_| {
        format!("invalid {name} value {val:?}: expected a non-negative integer number of seconds")
    })
}

fn non_empty(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn non_empty_path(opt: Option<PathBuf>) -> Option<PathBuf> {
    opt.filter(|p| !p.as_os_str().is_empty())
}

pub fn run() -> i32 {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(err) => {
            let code = err.exit_code();
            let _ = err.print();
            return code;
        }
    };

    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    execute(cli, &mut stdout, &mut stderr)
}

pub fn execute(cli: Cli, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let explicit_config = non_empty_path(cli.config);

    match cli.command {
        Commands::Init(args) => handle_init(args, explicit_config.as_deref(), out, err),
        Commands::CheckXcode(args) => handle_check_xcode(args, out, err),
        Commands::CheckCatalog(args) => {
            let loaded = match discover_config(explicit_config.as_deref()) {
                Ok(c) => c,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    return 1;
                }
            };
            handle_check_catalog(args, loaded.as_ref(), out, err)
        }
        Commands::CheckApp(args) => {
            let loaded = if let Some(cfg_path) = explicit_config.as_deref() {
                match discover_config(Some(cfg_path)) {
                    Ok(c) => c,
                    Err(e @ ConfigError::NotFound(_)) => {
                        let _ = writeln!(err, "error: {e}");
                        return 2;
                    }
                    Err(e) => {
                        let _ = writeln!(err, "error: {e}");
                        return 1;
                    }
                }
            } else if let Some(dir) = non_empty_path(args.dir.clone()) {
                match discover_config_from(&dir) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = writeln!(err, "error: {e}");
                        return 1;
                    }
                }
            } else {
                match discover_config(None) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = writeln!(err, "error: {e}");
                        return 1;
                    }
                }
            };
            handle_check_app(args, loaded.as_ref(), out, err)
        }
        Commands::Release(args) => {
            let loaded = match require_loaded_config(explicit_config.as_deref()) {
                Ok(c) => c,
                Err((code, msg)) => {
                    let _ = writeln!(err, "error: {msg}");
                    return code;
                }
            };
            handle_release(args, &loaded, err)
        }
        Commands::Run(args) => {
            let loaded = match require_loaded_config(explicit_config.as_deref()) {
                Ok(c) => c,
                Err((code, msg)) => {
                    let _ = writeln!(err, "error: {msg}");
                    return code;
                }
            };
            handle_run(args, &loaded, err)
        }
        Commands::Test(args) => {
            let loaded = match require_loaded_config(explicit_config.as_deref()) {
                Ok(c) => c,
                Err((code, msg)) => {
                    let _ = writeln!(err, "error: {msg}");
                    return code;
                }
            };
            handle_test(args, &loaded, err)
        }
        Commands::Testflight(args) => {
            let loaded = match require_loaded_config(explicit_config.as_deref()) {
                Ok(c) => c,
                Err((code, msg)) => {
                    let _ = writeln!(err, "error: {msg}");
                    return code;
                }
            };
            handle_testflight(args, &loaded, err)
        }
        Commands::Submit(cmd) => {
            let loaded = match discover_config(explicit_config.as_deref()) {
                Ok(c) => c,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    return 1;
                }
            };
            handle_submit(cmd, loaded.as_ref(), out, err)
        }
        Commands::ReleaseVersion(args) => {
            let loaded = match discover_config(explicit_config.as_deref()) {
                Ok(c) => c,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    return 1;
                }
            };
            handle_release_version(args, loaded.as_ref(), out, err)
        }
        Commands::OfferCodes(cmd) => {
            let loaded = match discover_config(explicit_config.as_deref()) {
                Ok(c) => c,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    return 1;
                }
            };
            handle_offer_codes(cmd, loaded.as_ref(), out, err)
        }
        Commands::Metadata(cmd) => {
            let loaded = match discover_config(explicit_config.as_deref()) {
                Ok(c) => c,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    return 1;
                }
            };
            handle_metadata(cmd, loaded.as_ref(), out, err)
        }
        Commands::Update(args) => handle_update(args, out, err),
    }
}

fn require_loaded_config(
    explicit: Option<&std::path::Path>,
) -> Result<LoadedConfig, (i32, String)> {
    match discover_config(explicit) {
        Ok(Some(cfg)) => Ok(cfg),
        Ok(None) => Err((
            2,
            "no fusspot.toml found in this directory or any parent; pass --config <path>."
                .to_string(),
        )),
        Err(e @ ConfigError::NotFound(_)) => Err((2, e.to_string())),
        Err(e) => Err((1, e.to_string())),
    }
}

fn handle_init(
    args: InitArgs,
    explicit_config: Option<&Path>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let (repo_dir, output_path) = if let Some(dir) = non_empty_path(args.dir) {
        let out_path = explicit_config
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dir.join(CONFIG_FILENAME));
        (dir, out_path)
    } else if let Some(cfg) = explicit_config {
        let dir = cfg
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        (dir, cfg.to_path_buf())
    } else {
        let dir = match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                let _ = writeln!(err, "error: failed to determine current directory: {e}");
                return 1;
            }
        };
        let out_path = dir.join(CONFIG_FILENAME);
        (dir, out_path)
    };

    let mut raw_platforms = args.platform_list;
    if let Some(p) = non_empty(args.platforms) {
        raw_platforms.push(p);
    }

    let opts = InitOptions {
        repo_dir,
        output_path,
        bundle_id: non_empty(args.bundle_id),
        team_id: non_empty(args.team_id),
        asc_app_id: non_empty(args.asc_app_id),
        project: non_empty_path(args.project),
        scheme: non_empty(args.scheme),
        platforms: split_platform_tokens(&raw_platforms),
        test_timeout: args.test_timeout,
        force: args.force,
        dry_run: args.dry_run || env_truthy("DRY_RUN"),
    };

    match init_repo(&opts) {
        Ok(res) => {
            if res.dry_run {
                let _ = write!(out, "{}", res.rendered);
                return 0;
            }
            let verb = if res.overwrote { "Updated" } else { "Created" };
            let plat_names: Vec<&str> = res
                .detected
                .platforms
                .iter()
                .map(|p| p.name.as_str())
                .collect();
            let _ = writeln!(out, "{verb} {}", res.output_path.display());
            let _ = writeln!(out, "  bundle_id:    {}", res.detected.bundle_id);
            let _ = writeln!(out, "  team_id:      {}", res.detected.team_id);
            let _ = writeln!(out, "  project:      {}", res.detected.project.display());
            let _ = writeln!(out, "  platforms:    {}", plat_names.join(", "));
            let _ = writeln!(out, "  test_timeout: {}s", res.detected.test_timeout);
            if let Some(cat) = &res.detected.string_catalog {
                let _ = writeln!(out, "  catalog:      {}", cat.display());
            }
            let _ = writeln!(out, "\nNext steps:");
            if res.detected.team_id_is_placeholder || res.detected.bundle_id_is_placeholder {
                let _ = writeln!(
                    out,
                    "  - Replace placeholder bundle_id/team_id values in {}",
                    res.output_path.display()
                );
            }
            if !res.detected.project_exists {
                if let Some(spec) = &res.detected.xcodegen_spec {
                    let _ = writeln!(
                        out,
                        "  - Run `xcodegen generate --spec {}` to generate {}",
                        spec.display(),
                        res.detected.project.display()
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "  - Update `project` in {} to point to your .xcodeproj",
                        res.output_path.display()
                    );
                }
            }
            if let Some(first_plat) = res.detected.platforms.first() {
                let _ = writeln!(
                    out,
                    "  - Verify with `fuss test {} --dry-run`",
                    first_plat.name
                );
            }
            0
        }
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            match e {
                InitError::UnknownPlatform(_) | InitError::InvalidDirectory(_) => 2,
                _ => 1,
            }
        }
    }
}

fn handle_update(args: UpdateArgs, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let opts = UpdateOptions {
        version: non_empty(args.version),
        check: args.check,
        force: args.force,
        dry_run: args.dry_run || env_truthy("DRY_RUN"),
        ..Default::default()
    };
    let transport = GitHubTransport::new();
    match run_update(&opts, &transport) {
        Ok(UpdateOutcome::UpToDate { current, latest }) => {
            let _ = writeln!(
                out,
                "fuss {current} is already up to date (latest: {latest})."
            );
            0
        }
        Ok(UpdateOutcome::NewerThanLatest { current, latest }) => {
            let _ = writeln!(
                out,
                "fuss {current} is newer than latest release {latest} (pass --force to reinstall {latest})."
            );
            0
        }
        Ok(UpdateOutcome::UpdateAvailable {
            current,
            target,
            target_triple,
        }) => {
            let _ = writeln!(out, "Update available: {current} -> {target}");
            if let Some(triple) = target_triple {
                let _ = writeln!(out, "  target: {triple}");
            } else {
                let _ = writeln!(
                    out,
                    "  target: no prebuilt binary for {}/{}; update via `cargo install --git https://github.com/heirloomlogic/Fusspot --force`",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                );
            }
            0
        }
        Ok(UpdateOutcome::DryRun {
            current,
            target,
            target_triple,
            install_path,
            archive_url,
        }) => {
            let _ = writeln!(
                out,
                "Dry run: would update fuss {current} -> {target} ({target_triple})"
            );
            let _ = writeln!(out, "  install_path: {}", install_path.display());
            let _ = writeln!(out, "  archive_url:  {archive_url}");
            0
        }
        Ok(UpdateOutcome::Updated {
            previous,
            version,
            installed_paths,
        }) => {
            let _ = writeln!(out, "Updated fuss {previous} -> {version}");
            for path in installed_paths {
                let _ = writeln!(out, "  installed: {}", path.display());
            }
            0
        }
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            match e {
                UpdateError::InvalidVersion(_) => 2,
                _ => 1,
            }
        }
    }
}

fn handle_check_xcode(args: CheckXcodeArgs, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let opts = XcodeResolveOptions {
        allow_beta: args.allow_beta_xcode || env_truthy("ALLOW_BETA_XCODE"),
        search_root: non_empty_path(args.search_root)
            .unwrap_or_else(|| PathBuf::from("/Applications")),
        active_dir: non_empty_path(args.active_dir),
        developer_dir: non_empty_path(args.developer_dir),
    };
    match resolve_gm_xcode(&opts) {
        Ok(resolved) => {
            for notice in &resolved.notices {
                let _ = writeln!(err, "{notice}");
            }
            let _ = writeln!(out, "{}", resolved.developer_dir.display());
            0
        }
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            1
        }
    }
}

fn handle_check_catalog(
    args: CheckCatalogArgs,
    loaded: Option<&LoadedConfig>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let catalog_path = non_empty_path(args.catalog).or_else(|| {
        loaded.and_then(|c| {
            c.config
                .checks
                .string_catalog
                .as_ref()
                .map(|p| c.resolve_path(p))
        })
    });
    let project_path = non_empty_path(args.project).or_else(|| {
        loaded.and_then(|c| {
            c.config
                .checks
                .pbxproj
                .as_ref()
                .map(|p| c.resolve_path(p))
                .or_else(|| {
                    c.config
                        .app
                        .as_ref()
                        .map(|a| c.resolve_path(&a.project).join("project.pbxproj"))
                })
        })
    });

    let (Some(catalog), Some(project)) = (catalog_path, project_path) else {
        let _ = writeln!(
            err,
            "error: pass --catalog <path> and --project <path>, or configure [checks].string_catalog in fusspot.toml"
        );
        return 2;
    };

    match catalog::check_catalog(&catalog, &project) {
        Ok(report) => {
            let _ = writeln!(
                out,
                "catalog ok: {} keys x {} languages, all translated",
                report.key_count, report.region_count
            );
            0
        }
        Err(CatalogError::ValidationFailed(report)) => {
            let _ = write!(err, "{}", report.format_failures());
            1
        }
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            1
        }
    }
}

fn handle_check_app(
    args: CheckAppArgs,
    loaded: Option<&LoadedConfig>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let repo_root = if let Some(dir) = non_empty_path(args.dir) {
        dir
    } else if let Some(cfg) = loaded {
        cfg.repo_root.clone()
    } else {
        match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                let _ = writeln!(err, "error: failed to determine current directory: {e}");
                return 1;
            }
        }
    };

    let mut raw_platforms = args.platform_list;
    if let Some(p) = non_empty(args.platforms) {
        raw_platforms.push(p);
    }
    let cli_platforms = split_platform_tokens(&raw_platforms);
    let platforms = if !cli_platforms.is_empty() {
        cli_platforms
    } else if let Some(cfg) = loaded {
        let active_default: Vec<String> = cfg
            .config
            .platforms
            .iter()
            .filter(|(_, p)| p.default && p.disabled_reason.is_none())
            .map(|(name, _)| name.clone())
            .collect();
        if !active_default.is_empty() {
            active_default
        } else {
            cfg.config
                .platforms
                .iter()
                .filter(|(_, p)| p.disabled_reason.is_none())
                .map(|(name, _)| name.clone())
                .collect()
        }
    } else {
        Vec::new()
    };

    let default_checks = ChecksConfig::default();
    let checks = loaded.map(|c| &c.config.checks).unwrap_or(&default_checks);
    let opts = AppCheckOptions {
        repo_root,
        source_dirs: checks.app_source_dirs.clone(),
        platforms,
        check_review_prompt: checks.review_prompt && !args.skip_review_prompt,
        check_redeem_code: checks.redeem_code && !args.skip_redeem_code,
        review_prompt_patterns: checks.review_prompt_patterns.clone(),
        redeem_code_patterns: checks.redeem_code_patterns.clone(),
    };

    match app_check::check_app(&opts) {
        Ok(report) => {
            let _ = write!(out, "{}", report.format_summary());
            if report.has_warnings() {
                1
            } else {
                0
            }
        }
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            match e {
                AppCheckError::InvalidDirectory(_) | AppCheckError::UnknownPlatform(_) => 2,
                AppCheckError::SourceDirNotFound(_) | AppCheckError::Io { .. } => 1,
            }
        }
    }
}

fn handle_release(args: ReleaseArgs, loaded: &LoadedConfig, err: &mut dyn Write) -> i32 {
    let mut raw_platforms = args.platform_list;
    if let Some(p) = non_empty(args.platforms) {
        raw_platforms.push(p);
    }
    let opts = ReleaseOptions {
        platforms: split_platform_tokens(&raw_platforms),
        allow_dirty: args.allow_dirty || env_truthy("ALLOW_DIRTY"),
        allow_beta_xcode: args.allow_beta_xcode || env_truthy("ALLOW_BETA_XCODE"),
        allow_app_warnings: args.allow_app_warnings || env_truthy("ALLOW_APP_WARNINGS"),
        beta_group: non_empty(args.beta_group),
        what_to_test: non_empty(args.what_to_test),
        dry_run: args.dry_run || env_truthy("DRY_RUN"),
        skip_upload: args.skip_upload,
        skip_distribute: args.skip_distribute,
    };
    match run_release(loaded, opts) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            1
        }
    }
}

fn handle_run(args: RunArgs, loaded: &LoadedConfig, err: &mut dyn Write) -> i32 {
    let opts = RunOptions {
        target: args.target,
        device: args.device,
        device_name: non_empty(args.device_name),
        simulator: non_empty(args.simulator),
        configuration: non_empty(args.configuration),
        build_only: args.build_only,
        generic: args.generic,
        open_app: args.open_app,
        dry_run: args.dry_run || env_truthy("DRY_RUN"),
        launch_args: non_empty(args.launch_args),
        app_args: args.app_args,
    };
    match run_app(loaded, opts) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            1
        }
    }
}

fn handle_test(args: TestArgs, loaded: &LoadedConfig, err: &mut dyn Write) -> i32 {
    let timeout = match args.timeout {
        Some(secs) => Some(secs),
        None => match env_u64("TEST_TIMEOUT") {
            Ok(v) => v,
            Err(msg) => {
                let _ = writeln!(err, "error: {msg}");
                return 2;
            }
        },
    };
    let opts = TestOptions {
        target: args.target,
        simulator: non_empty(args.simulator),
        timeout,
        dry_run: args.dry_run || env_truthy("DRY_RUN"),
        extra_args: args.extra_args,
    };
    match test_app(loaded, opts) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            1
        }
    }
}

fn handle_testflight(args: TestflightArgs, loaded: &LoadedConfig, err: &mut dyn Write) -> i32 {
    let mut raw_platforms = args.platform_list;
    if let Some(p) = non_empty(args.platforms) {
        raw_platforms.push(p);
    }
    let opts = TestFlightCommandOptions {
        build: args.build,
        version: non_empty(args.version),
        platforms: split_platform_tokens(&raw_platforms),
        beta_group: non_empty(args.beta_group),
        what_to_test: non_empty(args.what_to_test),
    };
    match run_testflight_only(loaded, opts) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            1
        }
    }
}

fn resolve_app_id(
    explicit: Option<String>,
    loaded: Option<&LoadedConfig>,
) -> Result<String, String> {
    non_empty(explicit)
        .or_else(|| loaded.and_then(|c| c.config.app.as_ref()?.asc_app_id.clone()))
        .ok_or_else(|| {
            "Missing App Store Connect app ID: pass --app-id <id> or set ASC_APP_ID.".to_string()
        })
}

fn handle_submit(
    cmd: SubmitCommand,
    loaded: Option<&LoadedConfig>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if let Err(e) = RealHelmRunner::ensure_installed() {
        let _ = writeln!(err, "error: {e}");
        return 1;
    }
    let runner = RealHelmRunner;

    match cmd.action {
        SubmitSubcommand::Version(args) => {
            let app_id = match resolve_app_id(args.app_id, loaded) {
                Ok(id) => id,
                Err(msg) => {
                    let _ = writeln!(err, "error: {msg}");
                    return 2;
                }
            };
            let platforms_opt = match resolve_requested_platforms(
                &args.platform_list,
                args.platforms.as_deref(),
                loaded,
            ) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    return 2;
                }
            };
            let platforms =
                platforms_opt.unwrap_or_else(|| vec!["mac".to_string(), "ios".to_string()]);
            let opts = SubmitVersionOptions {
                app_id,
                platforms,
                version: non_empty(args.version),
                attach_event: non_empty(args.attach_event),
                dry_run: args.dry_run || env_truthy("DRY_RUN"),
                yes: args.yes,
                json: args.json,
            };
            match submit_version(&opts, &runner, out) {
                Ok(code) => code,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    1
                }
            }
        }
        SubmitSubcommand::Event(args) => {
            let app_id = match resolve_app_id(args.app_id, loaded) {
                Ok(id) => id,
                Err(msg) => {
                    let _ = writeln!(err, "error: {msg}");
                    return 2;
                }
            };
            let platform_list = vec![args.platform];
            let norm = match normalize_platforms(&platform_list, None) {
                Ok(Some(v)) => v[0].clone(),
                Ok(None) => "ios".to_string(),
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    return 2;
                }
            };
            let opts = SubmitEventOptions {
                app_id,
                event_id: args.event_id,
                platform: norm,
                dry_run: args.dry_run || env_truthy("DRY_RUN"),
                yes: args.yes,
                json: args.json,
            };
            match submit_event(&opts, &runner, out) {
                Ok(code) => code,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    1
                }
            }
        }
        SubmitSubcommand::Nomination(args) => {
            let app_id = match resolve_app_id(args.app_id, loaded) {
                Ok(id) => id,
                Err(msg) => {
                    let _ = writeln!(err, "error: {msg}");
                    return 2;
                }
            };
            let opts = SubmitNominationOptions {
                app_id,
                nomination_id: args.nomination_id,
                dry_run: args.dry_run || env_truthy("DRY_RUN"),
                yes: args.yes,
                json: args.json,
            };
            match submit_nomination(&opts, &runner, out) {
                Ok(code) => code,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    1
                }
            }
        }
    }
}

fn handle_release_version(
    args: ReleaseVersionArgs,
    loaded: Option<&LoadedConfig>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let app_id = match resolve_app_id(args.app_id, loaded) {
        Ok(id) => id,
        Err(msg) => {
            let _ = writeln!(err, "error: {msg}");
            return 2;
        }
    };
    let platforms_opt =
        match resolve_requested_platforms(&args.platform_list, args.platforms.as_deref(), loaded) {
            Ok(p) => p,
            Err(e) => {
                let _ = writeln!(err, "error: {e}");
                return 2;
            }
        };
    let creds = match AscCredentials::from_env() {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            return 1;
        }
    };
    let client = AscClient::new(creds);
    let opts = ReleaseVersionOptions {
        app_id,
        platforms: platforms_opt.unwrap_or_default(),
        version: non_empty(args.version),
        dry_run: args.dry_run || env_truthy("DRY_RUN"),
        yes: args.yes,
        json: args.json,
    };
    match release_version(&opts, &client, out) {
        Ok(code) => code,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            1
        }
    }
}

fn handle_offer_codes(
    cmd: OfferCodesCommand,
    loaded: Option<&LoadedConfig>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if let Err(e) = RealHelmRunner::ensure_installed() {
        let _ = writeln!(err, "error: {e}");
        return 1;
    }
    let runner = RealHelmRunner;

    match cmd.action {
        OfferCodesSubcommand::List(args) => {
            let app_id = non_empty(args.app_id)
                .or_else(|| loaded.and_then(|c| c.config.app.as_ref()?.asc_app_id.clone()));
            let opts = OfferCodesListOptions {
                app_id,
                iap_id: non_empty(args.iap_id),
                json: args.json,
            };
            match list_offer_codes(&opts, &runner, out) {
                Ok(code) => code,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    1
                }
            }
        }
        OfferCodesSubcommand::Generate(args) => {
            let opts = OfferCodesGenerateOptions {
                iap_id: args.iap_id,
                offer_code_id: args.offer_code_id,
                count: args.count,
                expiration_date: args.expiration_date,
                environment: args.environment,
                export_csv: args.export_csv,
                include_redeem_links: args.include_redeem_links,
                dry_run: args.dry_run || env_truthy("DRY_RUN"),
                yes: args.yes,
                json: args.json,
            };
            match generate_offer_codes(&opts, &runner, out) {
                Ok(code) => code,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    1
                }
            }
        }
        OfferCodesSubcommand::Export(args) => {
            let opts = OfferCodesExportOptions {
                iap_id: args.iap_id,
                offer_code_id: args.offer_code_id,
                batch_id: args.batch_id,
                path: args.path,
                include_redeem_links: args.include_redeem_links,
                json: args.json,
            };
            match export_offer_codes(&opts, &runner, out) {
                Ok(code) => code,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    1
                }
            }
        }
    }
}

fn handle_metadata(
    cmd: MetadataCommand,
    loaded: Option<&LoadedConfig>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    match cmd.action {
        MetadataSubcommand::Lint(args) => {
            let file_arg = non_empty_path(args.file).or_else(|| {
                if args.title.is_none() && args.subtitle.is_none() && args.keywords.is_none() {
                    loaded.and_then(|c| c.config.store.listing.as_ref().map(|p| c.resolve_path(p)))
                } else {
                    None
                }
            });

            let results = if let Some(path) = file_arg {
                if !path.is_file() {
                    let _ = writeln!(err, "ERROR: file not found: {}", path.display());
                    return 2;
                }
                match lint_markdown(&path) {
                    Ok(res) => res,
                    Err(e) => {
                        let _ = writeln!(err, "error: {e}");
                        return 1;
                    }
                }
            } else if args.title.is_some() || args.subtitle.is_some() || args.keywords.is_some() {
                vec![lint_fields(
                    "CLI input",
                    args.title.as_deref().unwrap_or(""),
                    args.subtitle.as_deref().unwrap_or(""),
                    args.keywords.as_deref().unwrap_or(""),
                    args.promo.as_deref(),
                    &args.locale,
                )]
            } else {
                let _ = writeln!(
                    err,
                    "usage: fuss metadata lint <FILE> | --title ... --subtitle ... --keywords ..."
                );
                return 2;
            };

            print_lint_results(&results, args.strict, out)
        }
        MetadataSubcommand::Dump(args) => {
            let listing_path = resolve_listing_path(args.store_listing, loaded);
            let submission_path = resolve_submission_path(args.submission, loaded);
            let platforms_opt = match resolve_requested_platforms(
                &args.platform_list,
                args.platforms.as_deref(),
                loaded,
            ) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    return 1;
                }
            };
            let locales_opt = normalize_locales(&args.locale_list, args.locales.as_deref());
            let version_opt = non_empty(args.version);

            match parse_store_docs(
                &listing_path,
                Some(&submission_path),
                version_opt.as_deref(),
                platforms_opt.as_deref(),
            ) {
                Ok(docs) => {
                    let plats = platforms_opt.unwrap_or_else(|| docs.platforms.clone());
                    let locs = locales_opt.unwrap_or_else(|| docs.locales.clone());
                    let payload = dump_docs_json(&docs, &plats, &locs);
                    match serde_json::to_string_pretty(&payload) {
                        Ok(json_str) => {
                            let _ = writeln!(out, "{json_str}");
                            0
                        }
                        Err(e) => {
                            let _ = writeln!(err, "error: failed to serialize JSON: {e}");
                            1
                        }
                    }
                }
                Err(e) => {
                    let _ = writeln!(err, "error: {e}");
                    1
                }
            }
        }
        MetadataSubcommand::Diff(args) => {
            run_metadata_sync_cmd(MetadataAction::Diff, args, loaded, out, err)
        }
        MetadataSubcommand::Sync(args) => {
            run_metadata_sync_cmd(MetadataAction::Sync, args, loaded, out, err)
        }
    }
}

fn resolve_listing_path(explicit: Option<PathBuf>, loaded: Option<&LoadedConfig>) -> PathBuf {
    non_empty_path(explicit)
        .or_else(|| loaded.and_then(|c| c.config.store.listing.as_ref().map(|p| c.resolve_path(p))))
        .unwrap_or_else(|| PathBuf::from("Docs/STORE-LISTING.md"))
}

fn resolve_submission_path(explicit: Option<PathBuf>, loaded: Option<&LoadedConfig>) -> PathBuf {
    non_empty_path(explicit)
        .or_else(|| {
            loaded.and_then(|c| {
                c.config
                    .store
                    .submission
                    .as_ref()
                    .map(|p| c.resolve_path(p))
            })
        })
        .unwrap_or_else(|| PathBuf::from("Docs/SUBMISSION.md"))
}

fn resolve_requested_platforms(
    platform_list: &[String],
    platforms_str: Option<&str>,
    loaded: Option<&LoadedConfig>,
) -> Result<Option<Vec<String>>, MetadataError> {
    let explicit = normalize_platforms(platform_list, platforms_str)?;
    if explicit.is_some() {
        return Ok(explicit);
    }
    if let Some(cfg) = loaded {
        if !cfg.config.store.platforms.is_empty() {
            return normalize_platforms(&cfg.config.store.platforms, None);
        }
    }
    Ok(None)
}

fn run_metadata_sync_cmd(
    action: MetadataAction,
    args: MetadataSyncArgs,
    loaded: Option<&LoadedConfig>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let listing_path = resolve_listing_path(args.store_listing, loaded);
    let submission_path = resolve_submission_path(args.submission, loaded);
    let version_opt = non_empty(args.version);
    let locales_opt = normalize_locales(&args.locale_list, args.locales.as_deref());
    let platforms_opt =
        match resolve_requested_platforms(&args.platform_list, args.platforms.as_deref(), loaded) {
            Ok(p) => p,
            Err(e) => {
                let _ = writeln!(err, "error: {e}");
                return 1;
            }
        };

    let docs = match parse_store_docs(
        &listing_path,
        Some(&submission_path),
        version_opt.as_deref(),
        platforms_opt.as_deref(),
    ) {
        Ok(d) => d,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            return 1;
        }
    };

    let app_id = non_empty(args.app_id)
        .or_else(|| loaded.and_then(|c| c.config.app.as_ref()?.asc_app_id.clone()));
    let Some(app_id) = app_id else {
        let _ = writeln!(
            err,
            "error: Missing App Store Connect app ID: pass --app-id <id> or set ASC_APP_ID."
        );
        return 1;
    };

    if let Err(e) = RealHelmRunner::ensure_installed() {
        let _ = writeln!(err, "error: {e}");
        return 1;
    }

    let platforms = platforms_opt.unwrap_or_else(|| docs.platforms.clone());
    let locales = locales_opt.unwrap_or_else(|| docs.locales.clone());
    let dry_run = args.dry_run || env_truthy("DRY_RUN");
    let check = args.check || env_truthy("CHECK");

    let runner = RealHelmRunner;
    match run_diff_or_sync(
        action,
        &docs,
        &platforms,
        &locales,
        &app_id,
        version_opt.as_deref(),
        dry_run,
        check,
        args.strict,
        !args.skip_assets,
        &runner,
        out,
    ) {
        Ok(code) => code,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            1
        }
    }
}
