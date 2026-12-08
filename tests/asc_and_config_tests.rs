use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use fusspot::asc::testflight::{distribute_with_timing, next_build, preflight};
use fusspot::asc::{build_jwt, AscError, AscTransport};
use fusspot::config::{load_config, read_marketing_version, VersionSource};
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::{EncodePrivateKey, LineEnding};
use p256::SecretKey;
use serde_json::{json, Value};
use tempfile::TempDir;

#[test]
fn builds_and_verifies_es256_jwt() {
    let secret = SecretKey::from_slice(&[7u8; 32]).unwrap();
    let pem = secret.to_pkcs8_pem(LineEnding::LF).unwrap();
    let signing_key = SigningKey::from(&secret);
    let verifying_key = VerifyingKey::from(&signing_key);

    let token = build_jwt("KEY1234567", "ISSUER-UUID", &pem, 1_700_000_000).unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);

    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header["alg"], "ES256");
    assert_eq!(header["kid"], "KEY1234567");
    assert_eq!(header["typ"], "JWT");

    let payload: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(payload["iss"], "ISSUER-UUID");
    assert_eq!(payload["aud"], "appstoreconnect-v1");
    assert_eq!(payload["iat"], 1_700_000_000);
    assert_eq!(payload["exp"], 1_700_000_600);

    let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
    assert_eq!(sig_bytes.len(), 64); // IEEE P1363 raw r||s signature
    let signature = Signature::from_slice(&sig_bytes).unwrap();
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    verifying_key
        .verify(signing_input.as_bytes(), &signature)
        .unwrap();
}

#[test]
fn parses_gibbous_style_config_and_pbxproj_version() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("Gibbous.xcodeproj")).unwrap();
    fs::write(
        tmp.path().join("Gibbous.xcodeproj/project.pbxproj"),
        "\t\tMARKETING_VERSION = 1.1;\n\t\tPRODUCT_BUNDLE_IDENTIFIER = com.heirloomlogic.Gibbous;\n",
    )
    .unwrap();
    let cfg_path = tmp.path().join("fusspot.toml");
    fs::write(
        &cfg_path,
        r#"
[app]
bundle_id = "com.heirloomlogic.Gibbous"
team_id = "K23JVP3VA8"
asc_app_id = "6781829739"
project = "Gibbous.xcodeproj"
archive_flags = ["-skipPackagePluginValidation", "-skipMacroValidation"]

[platforms.mac]
scheme = "Gibbous"
required_extensions = ["Contents/PlugIns/GibbousWidgetExtension.appex"]
verify_sandbox = true
verify_hardened_runtime = true

[platforms.ios]
scheme = "Gibbous"
required_extensions = ["PlugIns/GibbousWidgetExtension.appex"]

[platforms.watch]
default = false
disabled_reason = "Watch-only app is released manually."

[checks]
string_catalog = "GibbousCore/Resources/Localizable.xcstrings"

[store]
listing = "Docs/STORE-LISTING.md"
submission = "Docs/SUBMISSION.md"
platforms = ["mac", "ios"]
"#,
    )
    .unwrap();

    let loaded = load_config(&cfg_path).unwrap();
    let app = loaded.require_app().unwrap();
    assert_eq!(app.bundle_id, "com.heirloomlogic.Gibbous");
    assert_eq!(app.asc_app_id.as_deref(), Some("6781829739"));
    assert_eq!(
        read_marketing_version(&loaded.repo_root, app).unwrap(),
        "1.1"
    );
    assert!(!loaded.config.platforms["watch"].default);
}

#[test]
fn parses_kitaka_style_config_and_xcodegen_version() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("Apple")).unwrap();
    fs::write(
        tmp.path().join("Apple/project.yml"),
        "name: Kitaka\nsettings:\n  base:\n    MARKETING_VERSION: \"1.3.0\"\n",
    )
    .unwrap();
    let cfg_path = tmp.path().join("fusspot.toml");
    fs::write(
        &cfg_path,
        r#"
[app]
bundle_id = "com.heirloomlogic.kitaka"
team_id = "K23JVP3VA8"
project = "Apple/Kitaka.xcodeproj"
version_source = { xcodegen = "Apple/project.yml" }
pre_build = ["xcodegen generate --spec Apple/project.yml"]

[platforms.ios]
scheme = "Kitaka"
[platforms.tv]
scheme = "KitakaTV"
[platforms.mac]
scheme = "KitakaMac"
"#,
    )
    .unwrap();

    let loaded = load_config(&cfg_path).unwrap();
    let app = loaded.require_app().unwrap();
    assert_eq!(
        app.version_source,
        Some(VersionSource::Xcodegen(PathBuf::from("Apple/project.yml")))
    );
    assert_eq!(
        read_marketing_version(&loaded.repo_root, app).unwrap(),
        "1.3.0"
    );
}

struct MockAsc {
    calls: RefCell<Vec<(String, String, Option<Value>)>>,
    fail_review_for_build: Option<String>,
}

impl AscTransport for MockAsc {
    fn call(
        &self,
        method: &str,
        path_or_url: &str,
        body: Option<&Value>,
        params: &[(&str, &str)],
    ) -> Result<Option<Value>, AscError> {
        self.calls
            .borrow_mut()
            .push((method.to_string(), path_or_url.to_string(), body.cloned()));

        match (method, path_or_url) {
            ("GET", "/v1/apps") => Ok(Some(json!({ "data": [{ "id": "app-1" }] }))),
            ("GET", "/v1/apps/app-1/betaGroups") => Ok(Some(json!({
                "data": [{
                    "id": "group-1",
                    "attributes": {
                        "name": "Public Beta",
                        "isInternalGroup": false,
                        "publicLinkEnabled": true,
                        "publicLink": "https://testflight.apple.com/join/abc"
                    }
                }],
                "links": {}
            }))),
            ("GET", "/v1/builds") => {
                let fields_builds = params
                    .iter()
                    .find(|(k, _)| *k == "fields[builds]")
                    .map(|(_, v)| *v);
                if fields_builds == Some("version") {
                    Ok(Some(json!({
                        "data": [
                            { "attributes": { "version": "10" } },
                            { "attributes": { "version": "12" } }
                        ],
                        "links": {}
                    })))
                } else if fields_builds == Some("processingState") {
                    let plat = params
                        .iter()
                        .find(|(k, _)| *k == "filter[preReleaseVersion.platform]")
                        .map(|(_, v)| *v)
                        .unwrap_or("");
                    let bid = if plat == "MAC_OS" { "b-mac" } else { "b-ios" };
                    Ok(Some(json!({
                        "data": [{ "id": bid, "attributes": { "processingState": "VALID" } }]
                    })))
                } else {
                    Ok(Some(json!({
                        "data": [],
                        "included": [{
                            "type": "betaBuildLocalizations",
                            "attributes": { "locale": "en-US", "whatsNew": "Previous notes" }
                        }]
                    })))
                }
            }
            ("GET", "/v1/builds/b-mac/betaBuildLocalizations") => Ok(Some(json!({
                "data": [{ "id": "loc-mac", "attributes": { "locale": "en-US" } }]
            }))),
            ("GET", "/v1/builds/b-ios/betaBuildLocalizations") => Ok(Some(json!({ "data": [] }))),
            ("PATCH", "/v1/betaBuildLocalizations/loc-mac")
            | ("POST", "/v1/betaBuildLocalizations")
            | ("POST", "/v1/betaGroups/group-1/relationships/builds") => Ok(None),
            ("POST", "/v1/betaAppReviewSubmissions") => {
                let build_id = body
                    .and_then(|b| b.pointer("/data/relationships/build/data/id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if self.fail_review_for_build.as_deref() == Some(build_id) {
                    return Err(AscError::Api {
                        status: 409,
                        method: "POST".into(),
                        path: "/v1/betaAppReviewSubmissions".into(),
                        detail: "Conflict: already submitted".into(),
                    });
                }
                Ok(None)
            }
            other => panic!("unexpected ASC call: {other:?} params={params:?}"),
        }
    }
}

#[test]
fn testflight_preflight_next_build_and_distribute() {
    let mock = MockAsc {
        calls: RefCell::new(Vec::new()),
        fail_review_for_build: None,
    };
    let plats = vec!["mac".to_string(), "ios".to_string()];

    let mut pre_out = Vec::new();
    preflight(
        &mock,
        "com.heirloomlogic.Gibbous",
        "1.1",
        &plats,
        "Public Beta",
        None,
        &mut pre_out,
    )
    .unwrap();
    let pre_str = String::from_utf8(pre_out).unwrap();
    assert!(pre_str.contains("app app-1"));
    assert!(pre_str.contains("Previous notes"));

    let next = next_build(&mock, "com.heirloomlogic.Gibbous").unwrap();
    assert_eq!(next, 13);

    let mut dist_out = Vec::new();
    distribute_with_timing(
        &mock,
        "com.heirloomlogic.Gibbous",
        "1.1",
        13,
        &plats,
        "Public Beta",
        Some("Test moonrise"),
        Duration::from_secs(10),
        Duration::from_millis(1),
        &mut dist_out,
    )
    .unwrap();
    let dist_str = String::from_utf8(dist_out).unwrap();
    assert!(dist_str.contains("MAC_OS: in Public Beta, submitted for Beta App Review"));
    assert!(dist_str.contains("IOS: in Public Beta, submitted for Beta App Review"));

    let calls = mock.calls.borrow();
    assert!(calls
        .iter()
        .any(|(m, p, _)| m == "PATCH" && p == "/v1/betaBuildLocalizations/loc-mac"));
    assert!(calls
        .iter()
        .any(|(m, p, _)| m == "POST" && p == "/v1/betaBuildLocalizations"));
}
