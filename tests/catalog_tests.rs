use std::fs;

use fusspot::catalog::{check_catalog, CatalogError};
use tempfile::TempDir;

const SAMPLE_PBXPROJ: &str = r#"
/* Begin PBXProject section */
	knownRegions = (
		en,
		es-MX,
		ja,
		Base,
	);
/* End PBXProject section */
"#;

#[test]
fn valid_catalog_passes() {
    let tmp = TempDir::new().unwrap();
    let pbx = tmp.path().join("project.pbxproj");
    let cat = tmp.path().join("Localizable.xcstrings");
    fs::write(&pbx, SAMPLE_PBXPROJ).unwrap();
    fs::write(
        &cat,
        r#"{
  "sourceLanguage": "en",
  "strings": {
    "Hello": {
      "localizations": {
        "en": { "stringUnit": { "state": "translated", "value": "Hello" } },
        "es-MX": { "stringUnit": { "state": "translated", "value": "Hola" } },
        "ja": { "stringUnit": { "state": "translated", "value": "こんにちは" } }
      }
    }
  },
  "version": "1.0"
}"#,
    )
    .unwrap();

    let report = check_catalog(&cat, &pbx).unwrap();
    assert_eq!(report.key_count, 1);
    assert_eq!(report.region_count, 3);
}

#[test]
fn reports_extraction_state_unfinished_and_missing_regions_together() {
    let tmp = TempDir::new().unwrap();
    let pbx = tmp.path().join("project.pbxproj");
    let cat = tmp.path().join("Localizable.xcstrings");
    fs::write(&pbx, SAMPLE_PBXPROJ).unwrap();
    fs::write(
        &cat,
        r#"{
  "sourceLanguage": "en",
  "strings": {
    "BadKey": {
      "extractionState": "manual",
      "localizations": {
        "en": { "stringUnit": { "state": "new", "value": "Bad" } },
        "es-MX": { "stringUnit": { "state": "translated", "value": "Malo" } }
      }
    }
  },
  "version": "1.0"
}"#,
    )
    .unwrap();

    let err = check_catalog(&cat, &pbx).unwrap_err();
    match err {
        CatalogError::ValidationFailed(report) => {
            assert_eq!(report.extracted, vec!["BadKey (extractionState: manual)"]);
            assert_eq!(report.unfinished, vec!["BadKey [en: new]"]);
            assert_eq!(report.untranslated, vec!["BadKey [ja]"]);
            let msg = report.format_failures();
            assert!(msg.contains("keys carrying an extractionState (1)"));
            assert!(msg.contains("units that are not translated (1)"));
            assert!(msg.contains("keys missing a language the project ships (1)"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn missing_known_regions_errors() {
    let tmp = TempDir::new().unwrap();
    let pbx = tmp.path().join("project.pbxproj");
    let cat = tmp.path().join("Localizable.xcstrings");
    fs::write(&pbx, "// no known regions here\n").unwrap();
    fs::write(&cat, r#"{"strings": {}}"#).unwrap();

    let err = check_catalog(&cat, &pbx).unwrap_err();
    assert!(matches!(err, CatalogError::MissingKnownRegions(_)));
}
