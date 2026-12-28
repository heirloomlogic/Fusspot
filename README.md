<p align="center">
  <img src=".github/Fusspot-logo@2x.png" alt="Fusspot" width="256">
</p>

# Fusspot (`fuss`)

Release safeguards, App Store Connect metadata tools, and TestFlight automation for Apple-platform apps.

Every time a launch or update reveals a preventable mistake — archiving with a Beta Xcode, shipping an uncompiled `.xcstrings` key, omitting a widget extension from an archive, or letting `STORE-LISTING.md` drift from App Store Connect — `Fusspot` turns the lesson into one shared check across every app repository.

[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org)
[![Platform](https://img.shields.io/badge/Platform-macOS%20|%20Linux-blue.svg)](https://github.com/heirloomlogic/Fusspot/releases)
[![CI](https://github.com/heirloomlogic/Fusspot/actions/workflows/ci.yml/badge.svg)](https://github.com/heirloomlogic/Fusspot/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/heirloomlogic/Fusspot?label=Release&color=blue)](https://github.com/heirloomlogic/Fusspot/releases)
[![License](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

## Install

### Cargo

```sh
cargo install --git https://github.com/heirloomlogic/Fusspot
```

This installs both `fuss` and `fusspot`.

### Prebuilt Release Binaries (macOS arm64 & Linux x86_64)

Download `fusspot-<tag>-aarch64-apple-darwin.tar.gz` or `fusspot-<tag>-x86_64-unknown-linux-gnu.tar.gz` from [GitHub Releases](https://github.com/heirloomlogic/Fusspot/releases) and verify against `SHA256SUMS.txt`.

### GitHub Actions

```yaml
- uses: heirloomlogic/Fusspot/.github/actions/setup-fusspot@<commit-sha>
  with:
    version: v0.2.0
```

## Configuration (`fusspot.toml`)

Place `fusspot.toml` at the repository root. `fuss` walks upward from the current working directory to locate it (or pass `--config <path>`).

```toml
[app]
bundle_id = "com.heirloomlogic.Gibbous"
team_id = "K23JVP3VA8"
asc_app_id = "6781829739"
project = "Gibbous.xcodeproj"
archive_flags = ["-skipPackagePluginValidation", "-skipMacroValidation", "-onlyUsePackageVersionsFromResolvedFile"]

[platforms.mac]
scheme = "Gibbous"
required_extensions = ["Contents/PlugIns/GibbousWidgetExtension.appex"]
verify_sandbox = true
verify_hardened_runtime = true

[platforms.ios]
scheme = "Gibbous"
min_runtime = "18.6"
required_extensions = ["PlugIns/GibbousWidgetExtension.appex"]

[platforms.watch]
scheme = "GibbousWatch"
min_runtime = "11.0"
default = false
disabled_reason = "No App Store Connect platform holds a watch-only app beside an iOS app on one record."

[run]
derived_data = ".context/DerivedData"
test_timeout = 600

[run.simulators]
iphone = "iPhone 17 Pro"
ipad = "iPad Pro 13-inch (M5)"
watch = "Apple Watch Series 11 (46mm)"

[checks]
string_catalog = "GibbousCore/Resources/Localizable.xcstrings"
# review_prompt = true        # default true for ios/mac; set false to waive
# redeem_code = true          # default true for ios/mac; set false to waive
# app_source_dirs = []        # optional subdirectories to scan instead of repo root
# review_prompt_patterns = [] # optional custom substrings/helper names
# redeem_code_patterns = []   # optional custom substrings/helper names

[store]
listing = "Docs/STORE-LISTING.md"
submission = "Docs/SUBMISSION.md"
platforms = ["mac", "ios"]
```

For XcodeGen projects, set `version_source = { xcodegen = "Apple/project.yml" }` and `pre_build = ["xcodegen generate --spec Apple/project.yml"]` under `[app]`. Set `product_name` on a `[platforms.<name>]` table when the built `.app` name differs from `scheme` (for example `scheme = "KitakaMac"`, `product_name = "Kitaka"`).

## Commands

### `fuss init`

Bootstraps a repository with a `fusspot.toml` configuration (setting `[run].test_timeout = 600` for a 10-minute per-test timeout by default):

```sh
fuss init                             # detect project settings in current directory and write fusspot.toml
fuss init path/to/repo --dry-run      # preview generated fusspot.toml on stdout without writing
fuss init --platform mac,ios          # restrict configured platforms
fuss init --test-timeout 900 --force  # override default test_timeout (600s) and overwrite existing config
```

- Auto-detects `.xcodeproj` (`project.pbxproj` bundle ID, Team ID, platforms, deployment targets, and shared `.xcscheme` files), XcodeGen `project.yml` (`version_source`, `pre_build`, targets), `.xcstrings` string catalogs, and `Docs/STORE-LISTING.md` / `Docs/SUBMISSION.md` when present, falling back to clean placeholders in empty repositories.

### `fuss run` & `fuss test`

Builds, installs, and launches (or tests) the app from `fusspot.toml`:

```sh
fuss run mac                          # quit running copies, register bundle, exec with attached stdio
fuss run iphone                       # reuse booted or newest Simulator, install, launch with --console-pty
fuss run iphone --device              # rank wired/connected paired iPhones via devicectl, install & launch
fuss run ipad --simulator "iPad Air"  # override target Simulator name or UDID
fuss run tv                           # Apple TV Simulator (or --device for paired Apple TV)
fuss run watch --build-only --generic # generic/platform=watchOS Simulator build
fuss run mac -- --my-app-flag         # forward trailing arguments (or pass --launch-args / LAUNCH_ARGS)
fuss test mac                         # run macOS tests
fuss test mac --timeout 120           # run macOS tests with a 120s per-test timeout
fuss test iphone                      # run iOS Simulator tests
```

- `fuss run` and `fuss test` use `[run].derived_data` (default `.context/DerivedData`) and `[run].build_flags` (defaulting to `[app].archive_flags` minus `-onlyUsePackageVersionsFromResolvedFile`), and intentionally allow Beta Xcode for local development.
- Set `[run].test_timeout` (defaults to `600` seconds / 10 minutes when omitted) or pass `--timeout <secs>` / `TEST_TIMEOUT=<secs>` to pass `-test-timeouts-enabled YES -default-test-execution-time-allowance <secs>` to `xcodebuild test`; pass `--timeout 0` (or set `test_timeout = 0` / `TEST_TIMEOUT=0`) to disable test timeouts.
- Set `[run].mac_launch = "open"` (or pass `--open-app`) if a macOS app should be opened via LaunchServices `open` rather than `exec`.

### `fuss check-xcode`

Ensures releases never archive with a Beta or seed Xcode (`*beta*` bundle name, `XcodeBeta` icon, or seed `ProductBuildVersion` matching `^[0-9]+[A-Z]5[0-9]{3}`):

- Auto-switches to the newest public (GM) `/Applications/Xcode*.app` when `xcode-select` points at a Beta (ignoring non-Xcode bundles like `Xcodes.app`).
- Rejects explicit `DEVELOPER_DIR` pointing at a Beta unless `--allow-beta-xcode` or `ALLOW_BETA_XCODE=1` is set.
- Prints the resolved `DEVELOPER_DIR` to stdout.

### `fuss check-catalog`

Validates a `.xcstrings` catalog against `knownRegions` in `project.pbxproj`:

- Fails on keys carrying `extractionState` (dropped from compiled `.lproj` bundles, breaking out-of-process widgets and notifications).
- Fails on units not marked `"translated"`.
- Fails on keys missing any language declared in `knownRegions`.

### `fuss check-app`

Statically inspects non-test `.swift` sources (ignoring comments, build/derived directories, and `*Tests*`) for App Store release capabilities that are enabled by default for `ios` and `mac` targets (and skipped for `watch`/`tv`-only targets):

- **`review_prompt`** — Checks for HeirloomCore `ReviewPrompt` presentation wiring (`.reviewPrompt(controller:)`, `.requestReviewIfEligible(in:)`), StoreKit (`@Environment(\.requestReview)`, `AppStore.requestReview`, `SKStoreReviewController.requestReview`), or custom `[checks].review_prompt_patterns`. Referencing `ReviewPromptController`, `.reviewPromptController(_:)`, `@Environment(\.reviewPromptController)`, or `.requestReviewIfEligible()` without presentation wiring emits a warning with partial evidence.
- **`redeem_code`** — Checks for HeirloomCore cross-platform helpers (`RedeemCodeButton(...)`, `.redeemCodeSheet(...)`, `.openRedeemCode(...)`, `RedeemCodeURL`), `presentOfferCodeRedeemSheet(from:)` (macOS 15+ `NSViewController` / macOS 27+ `NSWindow` / OS 27+ `UIViewController`), StoreKit iOS/visionOS-only APIs (`.offerCodeRedemption(`, `presentOfferCodeRedeemSheet(in:`, `presentCodeRedemptionSheet(`), Apple Redeem URLs (`apps.apple.com/redeem`, `freeProductCodeWizard`), or custom `[checks].redeem_code_patterns`. Targeting `mac` requires a cross-platform helper, `presentOfferCodeRedeemSheet(from:)`, URL path, or custom pattern.

```sh
fuss check-app                         # inspect repo configured by fusspot.toml (or current dir)
fuss check-app path/to/repo            # inspect another repo directory
fuss check-app --platform mac,ios      # override target platforms
fuss check-app --skip-redeem-code      # skip redeem code check for this run
```

Waive intentionally in `fusspot.toml` under `[checks]` (`review_prompt = false` or `redeem_code = false`), narrow scanned folders with `app_source_dirs`, or register shared helper names with `review_prompt_patterns` / `redeem_code_patterns`.

### `fuss release` & `fuss testflight <BUILD>`

Runs the full release pipeline:

1. Verifies a clean git working tree (unless `--allow-dirty` or `ALLOW_DIRTY=1`).
2. Resolves a GM Xcode via `check-xcode` and clears `DerivedData` if the Xcode build version changed.
3. Runs configured `pre_build` commands, `check-catalog`, and `check-app`. Missing `review_prompt` / `redeem_code` triggers a hard warning that pauses for explicit `[y/N]` confirmation (defaulting to abort/No in non-interactive runs; pass `--allow-app-warnings` or `ALLOW_APP_WARNINGS=1` to bypass).
4. Runs App Store Connect preflight (`ASC_KEY_ID`, `ASC_ISSUER_ID`, `ASC_KEY_PATH`), verifies the target beta group is external, checks `WHAT_TO_TEST` (or inherits from the newest build), and reserves the next build number.
5. Archives each target platform, checks `required_extensions`, checks `DTXcodeBuild` inside every archived `.app`, and verifies macOS codesign, bundle ID, Hardened Runtime, and App Sandbox.
6. Exports/uploads via `xcodebuild -exportArchive` and waits for TestFlight processing before attaching `What to Test`, adding to the beta group, and submitting for Beta App Review.

If upload succeeds and distribution times out or fails, finish with:

```sh
fuss testflight <BUILD>
```

### `fuss metadata`

- `fuss metadata lint [FILE]` — Checks App Store character limits (30/30/100/170), cross-field and internal keyword duplicates, comma spacing, filler words, universal Name/Subtitle parity across iOS/macOS, localized sections (`es-MX`, `ja`, etc.), screenshot table/list counts, and App Preview video planning.
- `fuss metadata diff` — Compares `STORE-LISTING.md` and `SUBMISSION.md` (including `## App Review notes` per platform) against live App Store Connect via `helm-asc` and audits attached builds, URLs, screenshots, and App Preview videos.
- `fuss metadata sync` — Pushes changed fields (including App Review notes via `review-info update`) to editable App Store Connect versions via `helm-asc`, deduplicating shared `appInfoLocalization` writes (`name`, `subtitle`) across universal iOS/macOS/tvOS platforms.
- `fuss metadata dump` — Emits parsed metadata docs as JSON.

### `fuss submit`, `fuss release-version`, & `fuss offer-codes`

Dry-run by default; pass `--yes` (without `--dry-run`) to execute live App Store Connect mutations. Pass `--json` for structured output.

- `fuss submit version [--app-id ID] [--platforms "mac ios"] [--version VER] [--attach-event ID] [--dry-run | --yes]` — Checks editable version + attached build, reuses or creates a draft submission, attaches the version (and optional event), and submits via `helm-asc`.
- `fuss submit event <EVENT_ID> [--app-id ID] [--platform ios|mac] [--dry-run | --yes]` — Verifies `inAppEvent readiness` (`isReady: true`), then creates a draft submission, attaches the event, and submits via `helm-asc`.
- `fuss submit nomination <NOMINATION_ID> [--app-id ID] [--dry-run | --yes]` — Checks `nominations show` for zero `submissionIssues`, runs `nominations submit --dry-run`, and submits with `--yes` via `helm-asc`.
- `fuss release-version [--app-id ID] [--platforms "mac ios"] [--version VER] [--dry-run | --yes]` — Works directly against the App Store Connect REST API (`POST /v1/appStoreVersionReleaseRequests`) without `helm-asc`, supporting both macOS and Linux for releasing `PENDING_DEVELOPER_RELEASE` versions.
- `fuss offer-codes list|generate|export` — Lists IAP offer codes, generates one-time code batches (`--count`, `--expiration-date YYYY-MM-DD`, `--environment production|sandbox`, optional `--export-csv` / `--include-redeem-links`), and exports existing batches to CSV via `helm-asc`.

### `fuss update`

Checks for or installs prebuilt releases from GitHub Releases (`aarch64-apple-darwin` and `x86_64-unknown-linux-gnu`):

```sh
fuss update                  # update to the latest GitHub Release
fuss update --check          # check if a newer release is available without installing
fuss update --version v0.2.0 # install a specific release tag (or 0.2.0)
fuss update --force          # reinstall even if already on the target version
fuss update --dry-run        # print target path and release URL without downloading
```

- Verifies the downloaded archive's SHA-256 digest against `SHA256SUMS.txt` before atomically replacing the current executable (and any regular-file `fusspot`/`fuss` sibling created by `cargo install`).

## Exit Codes

- `0` — Success
- `1` — Check, release, or metadata validation failure
- `2` — CLI usage or missing-configuration error

## License

MIT © [Heirloom Logic LLC](https://heirloomlogic.com)
