use std::cell::RefCell;
use std::fs;
use std::path::Path;

use fusspot::cli::{
    execute, Cli, Commands, MetadataCommand, MetadataDumpArgs, MetadataSubcommand, MetadataSyncArgs,
};
use fusspot::metadata::lint::{lint_fields, lint_markdown};
use fusspot::metadata::parser::{parse_store_docs, MetadataError};
use fusspot::metadata::sync::{run_diff_or_sync, HelmRunner, MetadataAction};
use serde_json::{json, Value};
use tempfile::TempDir;

const UNIVERSAL_STORE_LISTING: &str = r#"# Store Listing

## Name
```text
Gibbous: Moon Phase & Widget
```

## Subtitle
```text
Lunar Calendar, Moonrise & Sky
```

## Keywords
macOS:
```text
full,tracker,almanac,ephemeris,night,watch,sun,tide,eclipse,libration,menubar,desktop,phase
```
iOS/iPadOS:
```text
full,tracker,almanac,ephemeris,night,watch,sun,tide,eclipse,libration,lockscreen,iphone,ipad
```

## Promotional text
macOS:
```text
Live Moon phase in your menu bar and Dock.
```
iOS/iPadOS:
```text
Live Moon phase on your Home Screen and Lock Screen.
```

## macOS description
```text
Mac description body.
```

## iOS/iPadOS description
```text
iOS description body.
```

## Spanish (Mexico) (es-MX)

### es-MX Name
```text
Gibbous: Fases Lunares Widget
```

### es-MX Subtitle
```text
Calendario Lunar y Salida Luna
```

### es-MX Keywords
macOS:
```text
luna,llena,eclipse,almanaque,barra,menu,efemerides
```
iOS/iPadOS:
```text
luna,llena,eclipse,almanaque,pantalla,bloqueo,efemerides
```

### es-MX Promotional text
macOS:
```text
La Luna en vivo en tu barra de menu.
```
iOS/iPadOS:
```text
La Luna en vivo en tu pantalla de inicio.
```

### es-MX macOS description
```text
Descripcion para Mac.
```

### es-MX iOS/iPadOS description
```text
Descripcion para iOS.
```
"#;

const UNIVERSAL_SUBMISSION: &str = r#"# Submission

## 5. What's New

### macOS 1.1
```text
Mac 1.1 release notes.
```

### iOS 1.1
```text
iOS 1.1 release notes.
```
"#;

const SINGLE_PLATFORM_STORE_LISTING: &str = r#"# Store Listing

## 1. Name
```text
Edict: Daily Focus Timer
```

## 2. Subtitle
```text
Calm Pomodoro & Work Sessions
```

## 3. Keywords
```text
focus,timer,pomodoro,deep,work,productivity,session,clock,study,minimal,habit,tracker,countdown
```

## 4. Description
```text
Single-platform iOS description.
```

## Spanish (Mexico) (es-MX)

### Name
```text
Edict: Temporizador Enfoque
```

### Subtitle
```text
Pomodoro y Sesiones de Trabajo
```

### Keywords
```text
enfoque,temporizador,pomodoro,estudio,productividad,reloj,habitos
```

### Description
```text
Descripcion en espanol.
```
"#;

const SINGLE_PLATFORM_SUBMISSION: &str = r#"# Submission

## What's New

### 1.2
```text
Improved timer presets and Live Activity polish.
```
"#;

#[test]
fn parses_universal_multi_locale_docs() {
    let tmp = TempDir::new().unwrap();
    let listing = tmp.path().join("STORE-LISTING.md");
    let submission = tmp.path().join("SUBMISSION.md");
    fs::write(&listing, UNIVERSAL_STORE_LISTING).unwrap();
    fs::write(&submission, UNIVERSAL_SUBMISSION).unwrap();

    let docs = parse_store_docs(&listing, Some(&submission), None, None).unwrap();
    assert_eq!(docs.platforms, vec!["mac", "ios"]);
    assert_eq!(docs.locales, vec!["en-US", "es-MX"]);
    assert_eq!(
        docs.whats_new_versions.get("mac").map(String::as_str),
        Some("1.1")
    );
    assert_eq!(
        docs.whats_new_versions.get("ios").map(String::as_str),
        Some("1.1")
    );

    for locale in &docs.locales {
        let mac = &docs.entries[&("mac".into(), locale.clone())];
        let ios = &docs.entries[&("ios".into(), locale.clone())];
        assert_eq!(mac.name, ios.name);
        assert_eq!(mac.subtitle, ios.subtitle);
        assert_ne!(mac.description, ios.description);
    }

    assert_eq!(
        docs.entries[&("mac".into(), "en-US".into())]
            .whats_new
            .as_deref(),
        Some("Mac 1.1 release notes.")
    );
    assert_eq!(
        docs.entries[&("ios".into(), "en-US".into())]
            .whats_new
            .as_deref(),
        Some("iOS 1.1 release notes.")
    );
    assert!(docs.entries[&("ios".into(), "es-MX".into())]
        .whats_new
        .is_none());
}

#[test]
fn parses_single_platform_ios_docs_without_promo_text() {
    let tmp = TempDir::new().unwrap();
    let listing = tmp.path().join("STORE-LISTING.md");
    let submission = tmp.path().join("SUBMISSION.md");
    fs::write(&listing, SINGLE_PLATFORM_STORE_LISTING).unwrap();
    fs::write(&submission, SINGLE_PLATFORM_SUBMISSION).unwrap();

    let docs = parse_store_docs(&listing, Some(&submission), None, None).unwrap();
    assert_eq!(docs.platforms, vec!["ios"]);
    assert_eq!(docs.locales, vec!["en-US", "es-MX"]);
    assert_eq!(
        docs.whats_new_versions.get("ios").map(String::as_str),
        Some("1.2")
    );

    let en = &docs.entries[&("ios".into(), "en-US".into())];
    assert_eq!(en.name, "Edict: Daily Focus Timer");
    assert_eq!(en.subtitle, "Calm Pomodoro & Work Sessions");
    assert!(en.promotional_text.is_none());
    assert_eq!(en.description, "Single-platform iOS description.");
    assert_eq!(
        en.whats_new.as_deref(),
        Some("Improved timer presets and Live Activity polish.")
    );
    assert!(!en.as_field_map().contains_key("promotionalText"));

    let es = &docs.entries[&("ios".into(), "es-MX".into())];
    assert_eq!(es.name, "Edict: Temporizador Enfoque");
    assert_eq!(es.description, "Descripcion en espanol.");
}

#[test]
fn parses_markdown_table_and_marked_description_format() {
    let table_md = r#"# App Store Connect listing specification

## App Store Connect metadata

| Field | Value | Limit |
| --- | --- | --- |
| App Name | Edict | 30 characters |
| Subtitle | Electional astrology timing | 30 characters |
| Promotional Text | Guide a timing decision with an astrolabe. | 170 characters |
| Keywords | electional,astrology,timing,astrolabe,chart,planning | 100 characters |
| Platforms | iOS 26.0, iPadOS 26.0, macOS 26.0 | — |

## App Store description

<!-- app-store-description:start -->
Edict guides a conversation about when to begin an undertaking.
<!-- app-store-description:end -->
"#;

    let tmp = TempDir::new().unwrap();
    let p = tmp.path().join("app-store-listing.md");
    fs::write(&p, table_md).unwrap();

    let docs = parse_store_docs(&p, None, None, None).unwrap();
    assert_eq!(docs.platforms, vec!["mac", "ios"]);
    assert_eq!(docs.locales, vec!["en-US"]);

    let en_ios = &docs.entries[&("ios".into(), "en-US".into())];
    assert_eq!(en_ios.name, "Edict");
    assert_eq!(en_ios.subtitle, "Electional astrology timing");
    assert_eq!(
        en_ios.keywords,
        "electional,astrology,timing,astrolabe,chart,planning"
    );
    assert_eq!(
        en_ios.promotional_text.as_deref(),
        Some("Guide a timing decision with an astrolabe.")
    );
    assert_eq!(
        en_ios.description,
        "Edict guides a conversation about when to begin an undertaking."
    );
}

#[test]
fn parses_three_platform_ios_tv_mac_universal_record() {
    let tri_md = r#"# Store Listing

## Name
```text
Kitaka: Retro Space Shooter
```

## Subtitle
```text
Classic Arcade Shoot 'em Up
```

## Keywords
```text
alien,invasion,galaxy,games,spaceship,ship,shmup,80s,8bit,insect,swarm,hornet,wasp,derby
```

## Promotional text
```text
Five stages free, then unlock the full 25-stage arcade campaign once across iPhone, iPad, Mac, and Apple TV.
```

## Description
```text
Hold the line across 25 arcade stages with local co-op and Daily runs.
```
"#;
    let tmp = TempDir::new().unwrap();
    let p = tmp.path().join("store-listing.md");
    fs::write(&p, tri_md).unwrap();

    let requested = vec!["ios".to_string(), "tv".to_string(), "mac".to_string()];
    let docs = parse_store_docs(&p, None, None, Some(&requested)).unwrap();
    assert_eq!(docs.platforms, requested);

    for plat in ["ios", "tv", "mac"] {
        let entry = &docs.entries[&(plat.into(), "en-US".into())];
        assert_eq!(entry.name, "Kitaka: Retro Space Shooter");
        assert_eq!(entry.subtitle, "Classic Arcade Shoot 'em Up");
        assert_eq!(
            entry.description,
            "Hold the line across 25 arcade stages with local co-op and Daily runs."
        );
    }
}

#[test]
fn rejects_conflicting_platform_subtitles() {
    let bad_md = UNIVERSAL_STORE_LISTING.replace(
        "## Subtitle\n```text\nLunar Calendar, Moonrise & Sky\n```",
        "## Subtitles\nmacOS:\n```text\nMenu Bar, Moonrise & Calendar\n```\niOS/iPadOS:\n```text\nLunar Calendar, Moonrise & Sky\n```",
    );
    let tmp = TempDir::new().unwrap();
    let p = tmp.path().join("STORE-LISTING.md");
    fs::write(&p, bad_md).unwrap();

    let err = parse_store_docs(&p, None, None, None).unwrap_err();
    assert!(err.to_string().contains("conflicting Subtitle values"));
}

#[test]
fn cli_requires_app_id_for_diff_but_allows_dump_without_it() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path().join("STORE-LISTING.md");
    fs::write(&p, SINGLE_PLATFORM_STORE_LISTING).unwrap();
    let missing_sub = tmp.path().join("missing.md");

    let mut dump_out = Vec::new();
    let mut dump_err = Vec::new();
    let code = execute(
        Cli {
            config: Some(Path::new("/nonexistent").to_path_buf()),
            command: Commands::Metadata(MetadataCommand {
                action: MetadataSubcommand::Dump(MetadataDumpArgs {
                    store_listing: Some(p.clone()),
                    submission: Some(missing_sub.clone()),
                    platform_list: vec![],
                    platforms: None,
                    locale_list: vec![],
                    locales: None,
                    version: None,
                }),
            }),
        },
        &mut dump_out,
        &mut dump_err,
    );
    // Note: explicit missing --config isn't fatal on Metadata Dump? Wait: discover_config errors when explicit config doesn't exist.
    // Let's pass config: None from a temp directory or with existing empty config, or test Metadata Dump directly:
    assert_eq!(code, 1);

    // Run without --config in temp dir (no fusspot.toml present, and clear ASC_APP_ID not needed when passed None):
    let mut dump_out = Vec::new();
    let mut dump_err = Vec::new();
    let code = execute(
        Cli {
            config: None,
            command: Commands::Metadata(MetadataCommand {
                action: MetadataSubcommand::Dump(MetadataDumpArgs {
                    store_listing: Some(p.clone()),
                    submission: Some(missing_sub.clone()),
                    platform_list: vec![],
                    platforms: None,
                    locale_list: vec![],
                    locales: None,
                    version: None,
                }),
            }),
        },
        &mut dump_out,
        &mut dump_err,
    );
    assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&dump_err));
    let dumped: Value = serde_json::from_slice(&dump_out).unwrap();
    assert_eq!(dumped["platforms"], json!(["ios"]));
    assert!(dumped["entries"].get("ios:en-US").is_some());

    let mut diff_out = Vec::new();
    let mut diff_err = Vec::new();
    let empty_cfg = tmp.path().join("empty.toml");
    fs::write(&empty_cfg, "").unwrap();
    let diff_code = execute(
        Cli {
            config: Some(empty_cfg),
            command: Commands::Metadata(MetadataCommand {
                action: MetadataSubcommand::Diff(MetadataSyncArgs {
                    store_listing: Some(p),
                    submission: Some(missing_sub),
                    app_id: None,
                    platform_list: vec![],
                    platforms: None,
                    locale_list: vec![],
                    locales: None,
                    version: None,
                    dry_run: false,
                    check: false,
                    strict: false,
                    skip_assets: false,
                }),
            }),
        },
        &mut diff_out,
        &mut diff_err,
    );
    assert_eq!(diff_code, 1);
    assert!(String::from_utf8(diff_err).unwrap().contains("--app-id"));
}

struct FakeHelm<F>(F);

impl<F> HelmRunner for FakeHelm<F>
where
    F: Fn(&[String]) -> Result<String, MetadataError>,
{
    fn run_helm(&self, args: &[String]) -> Result<String, MetadataError> {
        (self.0)(args)
    }
}

#[test]
fn diff_and_sync_update_changed_fields_create_missing_and_dedupe_shared_app_info() {
    let tmp = TempDir::new().unwrap();
    let listing = tmp.path().join("STORE-LISTING.md");
    let submission = tmp.path().join("SUBMISSION.md");
    fs::write(&listing, UNIVERSAL_STORE_LISTING).unwrap();
    fs::write(&submission, UNIVERSAL_SUBMISSION).unwrap();
    let docs = parse_store_docs(&listing, Some(&submission), None, None).unwrap();

    let commands: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
    let runner = FakeHelm(|cmd: &[String]| {
        commands.borrow_mut().push(cmd.to_vec());
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["apps", "1234567890", "versions", "--platform", "macOS"] => Ok(json!([
                {"id": "ver-mac", "platform": "MAC_OS", "state": "PREPARE_FOR_SUBMISSION", "versionString": "1.1"}
            ])
            .to_string()),
            ["apps", "1234567890", "versions", "--platform", "iOS"] => Ok(json!([
                {"id": "ver-ios", "platform": "IOS", "state": "PREPARE_FOR_SUBMISSION", "versionString": "1.1"}
            ])
            .to_string()),
            ["version", "ver-mac", "localizations"] => Ok(json!({
                "versionID": "ver-mac",
                "localizations": [{"id": "loc-mac-en", "locale": "en-US"}]
            })
            .to_string()),
            ["version", "ver-ios", "localizations"] => Ok(json!({
                "versionID": "ver-ios",
                "localizations": [{"id": "loc-ios-en", "locale": "en-US"}]
            })
            .to_string()),
            ["localization", "loc-mac-en", "show"] => {
                let mac_en = &docs.entries[&("mac".into(), "en-US".into())];
                Ok(json!({
                    "locale": "en-US",
                    "values": {
                        "name": "Old Name",
                        "subtitle": "Old Subtitle",
                        "keywords": mac_en.keywords,
                        "promotionalText": mac_en.promotional_text,
                        "description": mac_en.description,
                        "whatsNew": mac_en.whats_new,
                    }
                })
                .to_string())
            }
            ["localization", "loc-ios-en", "show"] => {
                let ios_en = &docs.entries[&("ios".into(), "en-US".into())];
                Ok(json!({
                    "locale": "en-US",
                    "values": {
                        "name": "Old Name",
                        "subtitle": "Old Subtitle",
                        "keywords": "old,keywords",
                        "promotionalText": ios_en.promotional_text,
                        "description": ios_en.description,
                        "whatsNew": ios_en.whats_new,
                    }
                })
                .to_string())
            }
            ["version", "ver-mac", "show"] | ["version", "ver-ios", "show"] => {
                Ok(json!({"activeBuildID": "build-1"}).to_string())
            }
            ["version", "ver-mac", "screenshots"] | ["version", "ver-ios", "screenshots"] => {
                let ids: Vec<String> = (0..8).map(|i| i.to_string()).collect();
                Ok(json!({"sets": [{"locale": "en-US", "displayType": "APP_IPHONE_67", "itemIDs": ids}]}).to_string())
            }
            ["version", "ver-mac", "previews"] | ["version", "ver-ios", "previews"] => {
                Ok(json!({"items": [{"locale": "en-US", "displayType": "APP_IPHONE_67"}]}).to_string())
            }
            _ if cmd.iter().any(|c| c == "update" || c == "create") => {
                Ok(json!({"status": "ok"}).to_string())
            }
            _ => panic!("unexpected command: {cmd:?}"),
        }
    });

    let plats = vec!["mac".to_string(), "ios".to_string()];
    let locs = vec!["en-US".to_string(), "es-MX".to_string()];

    // 1. Diff with --check detects drift and makes zero write calls.
    let mut diff_out = Vec::new();
    let code = run_diff_or_sync(
        MetadataAction::Diff,
        &docs,
        &plats,
        &locs,
        "1234567890",
        None,
        false,
        true,
        false,
        true,
        &runner,
        &mut diff_out,
    )
    .unwrap();
    assert_eq!(code, 1);
    assert!(!commands
        .borrow()
        .iter()
        .any(|c| c.iter().any(|a| a == "update" || a == "create")));
    let diff_str = String::from_utf8(diff_out).unwrap();
    assert!(diff_str.contains("CREATE es-MX"));
    assert!(diff_str.contains("UPDATE en-US"));

    // 2. Live sync updates shared name/subtitle once on macOS (not redundantly on iOS) and creates es-MX.
    commands.borrow_mut().clear();
    let mut sync_out = Vec::new();
    let code = run_diff_or_sync(
        MetadataAction::Sync,
        &docs,
        &plats,
        &locs,
        "1234567890",
        None,
        false,
        false,
        false,
        true,
        &runner,
        &mut sync_out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let recorded = commands.borrow();
    let mac_en_updates: Vec<_> = recorded
        .iter()
        .filter(|c| c.len() >= 3 && c[0..3] == ["localization", "loc-mac-en", "update"])
        .collect();
    let ios_en_updates: Vec<_> = recorded
        .iter()
        .filter(|c| c.len() >= 3 && c[0..3] == ["localization", "loc-ios-en", "update"])
        .collect();
    assert_eq!(mac_en_updates.len(), 1);
    assert!(mac_en_updates[0].contains(&"--name".to_string()));
    assert!(mac_en_updates[0].contains(&"--subtitle".to_string()));
    assert_eq!(ios_en_updates.len(), 1);
    assert!(!ios_en_updates[0].contains(&"--name".to_string()));
    assert!(!ios_en_updates[0].contains(&"--subtitle".to_string()));
    assert!(ios_en_updates[0].contains(&"--keywords".to_string()));

    let creates: Vec<_> = recorded
        .iter()
        .filter(|c| c.iter().any(|a| a == "create"))
        .collect();
    assert_eq!(creates.len(), 2);
    assert!(creates[0].contains(&"--name".to_string()));
    assert!(!creates[1].contains(&"--name".to_string()));
}

#[test]
fn live_sync_refuses_non_editable_version_and_dry_run_plans_without_mutating() {
    let tmp = TempDir::new().unwrap();
    let listing = tmp.path().join("STORE-LISTING.md");
    let submission = tmp.path().join("SUBMISSION.md");
    fs::write(&listing, UNIVERSAL_STORE_LISTING).unwrap();
    fs::write(&submission, UNIVERSAL_SUBMISSION).unwrap();
    let docs = parse_store_docs(&listing, Some(&submission), None, None).unwrap();

    let commands: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
    let runner = FakeHelm(|cmd: &[String]| {
        commands.borrow_mut().push(cmd.to_vec());
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["apps", "1234567890", "versions", ..] => Ok(json!([
                {"id": "ver-live", "platform": "IOS", "state": "READY_FOR_SALE", "versionString": "1.0"}
            ])
            .to_string()),
            ["version", "ver-live", "localizations"] => Ok(json!({
                "versionID": "ver-live",
                "localizations": [{"id": "loc-en", "locale": "en-US"}]
            })
            .to_string()),
            ["localization", "loc-en", "show"] => Ok(json!({
                "locale": "en-US",
                "values": {"name": "Old Name", "subtitle": "Old Sub"}
            })
            .to_string()),
            _ => panic!("should not invoke mutating helm-asc on non-editable dry-run: {cmd:?}"),
        }
    });

    let err = run_diff_or_sync(
        MetadataAction::Sync,
        &docs,
        &["ios".into()],
        &["en-US".into()],
        "1234567890",
        None,
        false,
        false,
        false,
        true,
        &runner,
        &mut Vec::new(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("READY_FOR_SALE (not editable)"));

    commands.borrow_mut().clear();
    let mut buf = Vec::new();
    let code = run_diff_or_sync(
        MetadataAction::Sync,
        &docs,
        &["ios".into()],
        &["en-US".into(), "es-MX".into()],
        "1234567890",
        None,
        true,
        false,
        false,
        true,
        &runner,
        &mut buf,
    )
    .unwrap();
    assert_eq!(code, 0);
    let out = String::from_utf8(buf).unwrap();
    assert!(out.contains("DRY-RUN PLAN (needs editable draft): UPDATE en-US"));
    assert!(out.contains("DRY-RUN PLAN (needs editable draft): CREATE es-MX"));
    assert!(!commands
        .borrow()
        .iter()
        .any(|c| c.iter().any(|a| a == "update" || a == "create")));
}

#[test]
fn diff_audits_live_asc_screenshots_previews_build_and_urls() {
    let tmp = TempDir::new().unwrap();
    let listing = tmp.path().join("STORE-LISTING.md");
    let submission = tmp.path().join("SUBMISSION.md");
    fs::write(&listing, UNIVERSAL_STORE_LISTING).unwrap();
    fs::write(&submission, UNIVERSAL_SUBMISSION).unwrap();
    let docs = parse_store_docs(&listing, Some(&submission), None, None).unwrap();
    let ios_en = &docs.entries[&("ios".into(), "en-US".into())];

    let runner = FakeHelm(|cmd: &[String]| {
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["apps", "1234567890", "versions", "--platform", "iOS"] => Ok(json!([
                {"id": "ver-ios", "platform": "IOS", "state": "PREPARE_FOR_SUBMISSION", "versionString": "1.0"}
            ])
            .to_string()),
            ["version", "ver-ios", "localizations"] => Ok(json!({
                "versionID": "ver-ios",
                "localizations": [{"id": "loc-ios-en", "locale": "en-US"}]
            })
            .to_string()),
            ["localization", "loc-ios-en", "show"] => Ok(json!({
                "locale": "en-US",
                "values": {
                    "name": ios_en.name,
                    "subtitle": ios_en.subtitle,
                    "keywords": ios_en.keywords,
                    "promotionalText": ios_en.promotional_text,
                    "description": ios_en.description,
                    "whatsNew": ios_en.whats_new,
                    "supportURL": "",
                    "privacyPolicyURL": "",
                }
            })
            .to_string()),
            ["version", "ver-ios", "show"] => Ok(json!({"id": "ver-ios", "activeBuildID": ""}).to_string()),
            ["version", "ver-ios", "screenshots"] => Ok(json!({
                "sets": [{"locale": "en-US", "displayType": "APP_IPHONE_67", "itemIDs": ["1", "2", "3", "4"]}]
            })
            .to_string()),
            ["version", "ver-ios", "previews"] => Ok(json!({"items": []}).to_string()),
            _ => panic!("unexpected command: {cmd:?}"),
        }
    });

    let mut buf = Vec::new();
    let code = run_diff_or_sync(
        MetadataAction::Diff,
        &docs,
        &["ios".into()],
        &["en-US".into()],
        "1234567890",
        None,
        false,
        false,
        true,
        true,
        &runner,
        &mut buf,
    )
    .unwrap();
    assert_eq!(code, 1);
    let out = String::from_utf8(buf).unwrap();
    assert!(out.contains("no build attached"));
    assert!(out.contains("supportURL is empty"));
    assert!(out.contains("privacyPolicyURL is empty"));
    assert!(out.contains("APP_IPHONE_67: 4/8 screenshots"));
    assert!(out.contains("0 App Preview videos"));
}

#[test]
fn lints_localized_sections_numbered_screenshots_and_missing_preview_video() {
    let md = r#"# Listing
## Name
```text
Sample: Moon App
```
## Subtitle
```text
Lunar Sky & Calendar
```
## Keywords
```text
eclipse,tracker,almanac,widget,ephemeris,night,watch,sun,tide,libration,phase,crescent,astronomy,orbit
```
## Spanish (Mexico) (es-MX)
### es-MX Name
```text
Sample: Fases Lunares
```
### es-MX Subtitle
```text
Calendario Fases del Cielo
```
### es-MX Keywords
```text
eclipse,luna,almanaque,estrella,cielo,noche,astrologia,tiempo,calendario,widget,efemerides,orbita,ciclo
```
## Screenshots
1. Screen one
2. Screen two
3. Screen three
"#;

    let tmp = TempDir::new().unwrap();
    let p = tmp.path().join("STORE-LISTING.md");
    fs::write(&p, md).unwrap();

    let results = lint_markdown(&p).unwrap();
    let all_errors: Vec<String> = results.iter().flat_map(|r| r.errors.clone()).collect();
    let all_warnings: Vec<String> = results.iter().flat_map(|r| r.warnings.clone()).collect();

    assert!(
        all_errors.iter().any(|e| e.contains("fases")),
        "errors: {all_errors:?}"
    );
    assert!(
        all_errors.iter().any(|e| e.contains("calendario")),
        "errors: {all_errors:?}"
    );
    assert!(
        all_warnings.iter().any(|w| w.contains("3 items")),
        "warnings: {all_warnings:?}"
    );
    assert!(
        all_warnings.iter().any(|w| w.contains("App Preview video")),
        "warnings: {all_warnings:?}"
    );
}

#[test]
fn lint_handles_cjk_unicode_char_counts_and_duplicates() {
    // 15 Japanese chars = 45 UTF-8 bytes (>30 bytes, <=30 chars!)
    let title = "月の満ち欠けカレンダー月齢ウィ";
    assert_eq!(title.chars().count(), 15);
    assert!(title.len() > 30);

    let res = lint_fields(
        "ja",
        title,
        "月相と月の出ウィジェット",
        "月,月相,満月,月",
        None,
        "ja",
    );
    assert!(
        !res.errors.iter().any(|e| e.contains("exceeds 30 chars")),
        "errors: {:?}",
        res.errors
    );
    assert!(
        res.errors
            .iter()
            .any(|e| e.contains("Items repeated inside Keywords field: 月")),
        "errors: {:?}",
        res.errors
    );
    // CJK should NOT trigger Latin >=90 keyword utilization warning
    assert!(
        !res.warnings.iter().any(|w| w.contains("under-utilized")),
        "warnings: {:?}",
        res.warnings
    );
}

#[test]
fn parse_review_notes_extracts_mac_and_ios_and_skips_watch_and_prose() {
    let submission = r#"# Submitting Sample

## 6. App Review notes

Intro paragraph.

### macOS reviewer notes

```
Mac review notes line 1.
Mac review notes line 2.
```

### iOS reviewer notes

```
iOS review notes body.
```

### watchOS reviewer notes

```
Watch standalone notes.
```

### Holding one platform while the other is live

Prose only with no code fence.
"#;

    let parsed = fusspot::metadata::parser::parse_review_notes(
        submission,
        &["mac".to_string(), "ios".to_string()],
    );
    assert_eq!(parsed.len(), 2);
    assert_eq!(
        parsed.get("mac").map(String::as_str),
        Some("Mac review notes line 1.\nMac review notes line 2.")
    );
    assert_eq!(
        parsed.get("ios").map(String::as_str),
        Some("iOS review notes body.")
    );
    assert!(!parsed.contains_key("watch"));
}

#[test]
fn diff_and_sync_review_notes_detects_drift_dry_run_and_live_update() {
    let tmp = TempDir::new().unwrap();
    let listing_path = tmp.path().join("STORE-LISTING.md");
    let sub_path = tmp.path().join("SUBMISSION.md");
    fs::write(
        &listing_path,
        r#"# Listing
## Name
```text
Sample Moon
```
## Subtitle
```text
Lunar Phase & Sky
```
## Keywords
```text
moon,astronomy,ephemeris,almanac,widget,crescent,calendar,eclipse,night,sky,tracker,orbit,tide,watch
```
## macOS description
```text
A quiet lunar observatory on Mac.
```
"#,
    )
    .unwrap();
    fs::write(
        &sub_path,
        r#"# Submission
## 6. App Review notes
### macOS reviewer notes
```
Desired macOS review notes.
```
"#,
    )
    .unwrap();

    let docs = parse_store_docs(
        &listing_path,
        Some(&sub_path),
        Some("1.2"),
        Some(&["mac".into()]),
    )
    .unwrap();
    assert_eq!(
        docs.review_notes.get("mac").map(String::as_str),
        Some("Desired macOS review notes.")
    );

    // 1. In sync
    let in_sync_runner = FakeHelm(|cmd: &[String]| {
        match cmd.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["apps", "999", "versions", "--platform", "macOS"] => Ok(json!([
            {"id": "v-mac", "versionString": "1.2", "state": "PREPARE_FOR_SUBMISSION"}
        ])
        .to_string()),
        ["version", "v-mac", "localizations"] => Ok(json!({
            "localizations": [{"locale": "en-US", "id": "loc-en"}]
        })
        .to_string()),
        ["localization", "loc-en", "show"] => Ok(json!({
            "values": {
                "name": "Sample Moon",
                "subtitle": "Lunar Phase & Sky",
                "keywords": "moon,astronomy,ephemeris,almanac,widget,crescent,calendar,eclipse,night,sky,tracker,orbit,tide,watch",
                "description": "A quiet lunar observatory on Mac."
            }
        })
        .to_string()),
        ["version", "v-mac", "review-info"] => Ok(json!({
            "exists": true,
            "reviewDetail": {"notes": "Desired macOS review notes."}
        })
        .to_string()),
        _ => panic!("unexpected command: {cmd:?}"),
        }
    });

    let mut out = Vec::new();
    let code = run_diff_or_sync(
        MetadataAction::Diff,
        &docs,
        &["mac".into()],
        &["en-US".into()],
        "999",
        Some("1.2"),
        false,
        true,
        false,
        false,
        &in_sync_runner,
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 0);
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("OK review-info notes (in sync, 27 chars)"));

    // 2. Drift dry-run does NOT call update
    let dry_runner = FakeHelm(|cmd: &[String]| {
        match cmd.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["apps", "999", "versions", "--platform", "macOS"] => Ok(json!([
            {"id": "v-mac", "versionString": "1.2", "state": "PREPARE_FOR_SUBMISSION"}
        ])
        .to_string()),
        ["version", "v-mac", "localizations"] => Ok(json!({
            "localizations": [{"locale": "en-US", "id": "loc-en"}]
        })
        .to_string()),
        ["localization", "loc-en", "show"] => Ok(json!({
            "values": {
                "name": "Sample Moon",
                "subtitle": "Lunar Phase & Sky",
                "keywords": "moon,astronomy,ephemeris,almanac,widget,crescent,calendar,eclipse,night,sky,tracker,orbit,tide,watch",
                "description": "A quiet lunar observatory on Mac."
            }
        })
        .to_string()),
        ["version", "v-mac", "review-info"] => Ok(json!({
            "exists": true,
            "reviewDetail": {"notes": "Old review notes."}
        })
        .to_string()),
        _ => panic!("unexpected command: {cmd:?}"),
        }
    });

    let mut out = Vec::new();
    let code = run_diff_or_sync(
        MetadataAction::Sync,
        &docs,
        &["mac".into()],
        &["en-US".into()],
        "999",
        Some("1.2"),
        true,
        false,
        false,
        false,
        &dry_runner,
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("UPDATE review-info notes:"));
    assert!(text.contains("DRY-RUN: helm-asc version v-mac review-info update --notes <27 chars>"));

    // 3. Live sync calls review-info update
    let live_runner = FakeHelm(|cmd: &[String]| {
        match cmd.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["apps", "999", "versions", "--platform", "macOS"] => Ok(json!([
            {"id": "v-mac", "versionString": "1.2", "state": "PREPARE_FOR_SUBMISSION"}
        ])
        .to_string()),
        ["version", "v-mac", "localizations"] => Ok(json!({
            "localizations": [{"locale": "en-US", "id": "loc-en"}]
        })
        .to_string()),
        ["localization", "loc-en", "show"] => Ok(json!({
            "values": {
                "name": "Sample Moon",
                "subtitle": "Lunar Phase & Sky",
                "keywords": "moon,astronomy,ephemeris,almanac,widget,crescent,calendar,eclipse,night,sky,tracker,orbit,tide,watch",
                "description": "A quiet lunar observatory on Mac."
            }
        })
        .to_string()),
        ["version", "v-mac", "review-info"] => Ok(json!({
            "exists": true,
            "reviewDetail": {"notes": "Old review notes."}
        })
        .to_string()),
        ["version", "v-mac", "review-info", "update", "--notes", "Desired macOS review notes."] => {
            Ok(json!({"ok": true}).to_string())
        }
        _ => panic!("unexpected command: {cmd:?}"),
        }
    });

    let mut out = Vec::new();
    let code = run_diff_or_sync(
        MetadataAction::Sync,
        &docs,
        &["mac".into()],
        &["en-US".into()],
        "999",
        Some("1.2"),
        false,
        false,
        false,
        false,
        &live_runner,
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 0);
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("SYNCED review-info notes"));
}
