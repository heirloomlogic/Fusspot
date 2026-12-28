use std::path::PathBuf;
use std::sync::Mutex;

use fusspot::asc::offer_codes::{
    export_offer_codes, generate_offer_codes, list_offer_codes, OfferCodesExportOptions,
    OfferCodesGenerateOptions, OfferCodesListOptions,
};
use fusspot::asc::release_version::{release_version, ReleaseVersionOptions};
use fusspot::asc::submit::{
    submit_event, submit_nomination, submit_version, SubmitEventOptions, SubmitNominationOptions,
    SubmitVersionOptions,
};
use fusspot::asc::{AscError, AscTransport};
use fusspot::metadata::parser::MetadataError;
use fusspot::metadata::sync::HelmRunner;
use serde_json::{json, Value};

struct MockHelm<F> {
    calls: Mutex<Vec<Vec<String>>>,
    handler: F,
}

impl<F> MockHelm<F> {
    fn new(handler: F) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            handler,
        }
    }

    fn recorded(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }
}

impl<F> HelmRunner for MockHelm<F>
where
    F: Fn(&[String]) -> Result<String, MetadataError>,
{
    fn run_helm(&self, args: &[String]) -> Result<String, MetadataError> {
        self.calls.lock().unwrap().push(args.to_vec());
        (self.handler)(args)
    }
}

struct MockAsc<F> {
    calls: Mutex<Vec<(String, String, Option<Value>)>>,
    handler: F,
}

impl<F> MockAsc<F> {
    fn new(handler: F) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            handler,
        }
    }

    fn recorded(&self) -> Vec<(String, String, Option<Value>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl<F> AscTransport for MockAsc<F>
where
    F: Fn(&str, &str, Option<&Value>, &[(&str, &str)]) -> Result<Option<Value>, AscError>,
{
    fn call(
        &self,
        method: &str,
        path_or_url: &str,
        body: Option<&Value>,
        params: &[(&str, &str)],
    ) -> Result<Option<Value>, AscError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), path_or_url.to_string(), body.cloned()));
        (self.handler)(method, path_or_url, body, params)
    }
}

#[test]
fn submit_version_dry_run_and_live() {
    let runner = MockHelm::new(|args: &[String]| {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["apps", "6781829739", "versions", "--platform", "macOS"] => Ok(json!([
                {"id": "ver-mac", "versionString": "1.2", "state": "PREPARE_FOR_SUBMISSION"}
            ])
            .to_string()),
            ["version", "ver-mac", "show"] => Ok(json!({
                "id": "ver-mac",
                "activeBuildID": "build-13",
                "releaseType": "MANUAL"
            })
            .to_string()),
            [
                "apps",
                "6781829739",
                "submissions",
                "--platform",
                "macOS",
                "--state",
                "readyForReview",
            ] => Ok(json!([]).to_string()),
            ["apps", "6781829739", "submissions", "create", "--platform", "macOS"] => {
                Ok(json!({"submissionID": "sub-123"}).to_string())
            }
            ["submission", "sub-123", "add-version", "--version", "ver-mac", "--yes"] => {
                Ok(json!({"ok": true}).to_string())
            }
            ["submission", "sub-123", "add-event", "--event", "ev-1"] => {
                Ok(json!({"ok": true}).to_string())
            }
            ["submission", "sub-123", "submit", "--yes"] => Ok(json!({"state": "WAITING"}).to_string()),
            _ => panic!("unexpected helm call: {refs:?}"),
        }
    });

    // Dry-run does not create submission or submit
    let mut out = Vec::new();
    let code = submit_version(
        &SubmitVersionOptions {
            app_id: "6781829739".into(),
            platforms: vec!["mac".into()],
            version: Some("1.2".into()),
            attach_event: Some("ev-1".into()),
            dry_run: true,
            yes: true, // dry_run must still win
            json: true,
        },
        &runner,
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let parsed: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(parsed["dryRun"], true);
    assert_eq!(parsed["versions"][0]["activeBuildID"], "build-13");
    assert_eq!(runner.recorded().len(), 3);

    // Live run executes create -> add-version -> add-event -> submit
    let mut live_out = Vec::new();
    let live_code = submit_version(
        &SubmitVersionOptions {
            app_id: "6781829739".into(),
            platforms: vec!["mac".into()],
            version: Some("1.2".into()),
            attach_event: Some("ev-1".into()),
            dry_run: false,
            yes: true,
            json: true,
        },
        &runner,
        &mut live_out,
    )
    .unwrap();
    assert_eq!(live_code, 0);
    let live_parsed: Value = serde_json::from_slice(&live_out).unwrap();
    assert_eq!(live_parsed["dryRun"], false);
    assert_eq!(live_parsed["versions"][0]["submissionID"], "sub-123");
    assert_eq!(runner.recorded().len(), 10);
}

#[test]
fn submit_event_fails_when_not_ready_and_succeeds_in_dry_run_and_live() {
    let not_ready = MockHelm::new(|_: &[String]| {
        Ok(json!({
            "isReady": false,
            "checks": [
                {"id": "badge", "isComplete": true},
                {"id": "eventCard", "isComplete": false}
            ]
        })
        .to_string())
    });
    let mut out = Vec::new();
    let code = submit_event(
        &SubmitEventOptions {
            app_id: "6781829739".into(),
            event_id: "ev-1".into(),
            platform: "ios".into(),
            dry_run: false,
            yes: true,
            json: false,
        },
        &not_ready,
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 1);
    assert!(String::from_utf8(out).unwrap().contains("eventCard"));

    let ready = MockHelm::new(|args: &[String]| {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["inAppEvent", "ev-1", "readiness"] => Ok(json!({
                "isReady": true,
                "checks": [{"id": "badge", "isComplete": true}]
            })
            .to_string()),
            ["apps", "6781829739", "submissions", "create", "--platform", "iOS"] => {
                Ok(json!({"id": "sub-ev"}).to_string())
            }
            ["submission", "sub-ev", "add-event", "--event", "ev-1"] => {
                Ok(json!({"ok": true}).to_string())
            }
            ["submission", "sub-ev", "submit", "--yes"] => Ok(json!({"ok": true}).to_string()),
            _ => panic!("unexpected call: {refs:?}"),
        }
    });

    let mut dry_out = Vec::new();
    let dry_code = submit_event(
        &SubmitEventOptions {
            app_id: "6781829739".into(),
            event_id: "ev-1".into(),
            platform: "ios".into(),
            dry_run: true,
            yes: false,
            json: true,
        },
        &ready,
        &mut dry_out,
    )
    .unwrap();
    assert_eq!(dry_code, 0);
    assert_eq!(ready.recorded().len(), 1);

    let mut live_out = Vec::new();
    let live_code = submit_event(
        &SubmitEventOptions {
            app_id: "6781829739".into(),
            event_id: "ev-1".into(),
            platform: "ios".into(),
            dry_run: false,
            yes: true,
            json: true,
        },
        &ready,
        &mut live_out,
    )
    .unwrap();
    assert_eq!(live_code, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&live_out).unwrap()["submissionID"],
        "sub-ev"
    );
}

#[test]
fn submit_nomination_checks_issues_and_dry_runs() {
    let runner = MockHelm::new(|args: &[String]| {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["nominations", "show", "--app-id", "6781829739", "--id", "nom-1"] => Ok(json!({
                "nominations": [{"id": "nom-1", "name": "Wolf Supermoon", "state": "draft"}],
                "submissionIssues": {"nom-1": []}
            })
            .to_string()),
            ["nominations", "submit", "--app-id", "6781829739", "--id", "nom-1", "--dry-run"] => {
                Ok(json!({"dryRun": true, "status": "success"}).to_string())
            }
            ["nominations", "submit", "--app-id", "6781829739", "--id", "nom-1", "--yes"] => {
                Ok(json!({"dryRun": false, "status": "submitted"}).to_string())
            }
            _ => panic!("unexpected call: {refs:?}"),
        }
    });

    let mut out = Vec::new();
    let code = submit_nomination(
        &SubmitNominationOptions {
            app_id: "6781829739".into(),
            nomination_id: "nom-1".into(),
            dry_run: false,
            yes: false,
            json: true,
        },
        &runner,
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let parsed: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(parsed["dryRun"], true);
    assert_eq!(parsed["submitted"], false);
    assert_eq!(runner.recorded().len(), 2);

    let mut live_out = Vec::new();
    let live_code = submit_nomination(
        &SubmitNominationOptions {
            app_id: "6781829739".into(),
            nomination_id: "nom-1".into(),
            dry_run: false,
            yes: true,
            json: true,
        },
        &runner,
        &mut live_out,
    )
    .unwrap();
    assert_eq!(live_code, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&live_out).unwrap()["submitted"],
        true
    );
}

#[test]
fn release_version_dry_run_reports_non_pending_and_live_posts_release_request() {
    let client = MockAsc::new(|method: &str, path: &str, body: Option<&Value>, _params: &[(&str, &str)]| match (method, path) {
        ("GET", "/v1/apps/6781829739/appStoreVersions") => Ok(Some(json!({
            "data": [
                {
                    "id": "ver-mac",
                    "attributes": {
                        "platform": "MAC_OS",
                        "versionString": "1.2",
                        "appStoreState": "PENDING_DEVELOPER_RELEASE"
                    }
                },
                {
                    "id": "ver-ios",
                    "attributes": {
                        "platform": "IOS",
                        "versionString": "1.2",
                        "appStoreState": "PREPARE_FOR_SUBMISSION"
                    }
                }
            ]
        }))),
        ("POST", "/v1/appStoreVersionReleaseRequests") => {
            let b = body.expect("body required");
            assert_eq!(b["data"]["type"], "appStoreVersionReleaseRequests");
            assert_eq!(
                b["data"]["relationships"]["appStoreVersion"]["data"]["id"],
                "ver-mac"
            );
            Ok(Some(json!({"data": {"id": "rel-req-1"}})))
        }
        _ => panic!("unexpected ASC call: {method} {path}"),
    });

    let mut dry_out = Vec::new();
    let dry_code = release_version(
        &ReleaseVersionOptions {
            app_id: "6781829739".into(),
            platforms: vec!["mac".into(), "ios".into()],
            version: Some("1.2".into()),
            dry_run: true,
            yes: false,
            json: true,
        },
        &client,
        &mut dry_out,
    )
    .unwrap();
    assert_eq!(dry_code, 0);
    let dry_val: Value = serde_json::from_slice(&dry_out).unwrap();
    assert_eq!(dry_val["pendingCount"], 1);
    assert_eq!(client.recorded().len(), 1);

    let mut live_out = Vec::new();
    let live_code = release_version(
        &ReleaseVersionOptions {
            app_id: "6781829739".into(),
            platforms: vec!["mac".into(), "ios".into()],
            version: Some("1.2".into()),
            dry_run: false,
            yes: true,
            json: true,
        },
        &client,
        &mut live_out,
    )
    .unwrap();
    assert_eq!(live_code, 0);
    let live_val: Value = serde_json::from_slice(&live_out).unwrap();
    assert_eq!(live_val["released"][0]["releaseRequestID"], "rel-req-1");
    assert_eq!(client.recorded().len(), 3);
}

#[test]
fn offer_codes_list_generate_and_export() {
    let runner = MockHelm::new(|args: &[String]| {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["apps", "6781829739", "inAppPurchases"] => Ok(json!([
                {"id": "6840493087", "name": "Full Observatory"}
            ])
            .to_string()),
            ["inAppPurchase", "6840493087", "offers"] => Ok(json!({
                "id": "6840493087",
                "name": "Full Observatory",
                "offerCodes": [
                    {
                        "id": "oc-1",
                        "name": "Gibbous Launch",
                        "isActive": true,
                        "productionCodeCount": 0,
                        "sandboxCodeCount": 10,
                        "customerEligibilities": ["nonSpender"]
                    }
                ]
            })
            .to_string()),
            [
                "inAppPurchase",
                "6840493087",
                "offers",
                "offer-code",
                "oc-1",
                "create-one-time-code",
                "--number-of-codes",
                "25",
                "--expiration-date",
                "2027-03-15",
                "--environment",
                "production",
                "--dry-run",
            ] => Ok(json!({"dryRun": true}).to_string()),
            [
                "inAppPurchase",
                "6840493087",
                "offers",
                "offer-code",
                "oc-1",
                "create-one-time-code",
                "--number-of-codes",
                "25",
                "--expiration-date",
                "2027-03-15",
                "--environment",
                "production",
                "--yes",
            ] => Ok(json!({"batch": {"id": "batch-9"}}).to_string()),
            [
                "inAppPurchase",
                "6840493087",
                "offers",
                "offer-code",
                "oc-1",
                "export-one-time-codes",
                "--batch-id",
                "batch-9",
                "--path",
                "/tmp/codes.csv",
                "--include-redeem-links",
            ] => Ok(json!({"exported": true}).to_string()),
            _ => panic!("unexpected call: {refs:?}"),
        }
    });

    let mut list_out = Vec::new();
    let code = list_offer_codes(
        &OfferCodesListOptions {
            app_id: Some("6781829739".into()),
            iap_id: None,
            json: false,
        },
        &runner,
        &mut list_out,
    )
    .unwrap();
    assert_eq!(code, 0);
    assert!(String::from_utf8(list_out).unwrap().contains("Gibbous Launch"));

    let mut dry_out = Vec::new();
    let dry_code = generate_offer_codes(
        &OfferCodesGenerateOptions {
            iap_id: "6840493087".into(),
            offer_code_id: "oc-1".into(),
            count: 25,
            expiration_date: "2027-03-15".into(),
            environment: "production".into(),
            export_csv: Some(PathBuf::from("/tmp/codes.csv")),
            include_redeem_links: true,
            dry_run: true,
            yes: false,
            json: true,
        },
        &runner,
        &mut dry_out,
    )
    .unwrap();
    assert_eq!(dry_code, 0);
    assert_eq!(serde_json::from_slice::<Value>(&dry_out).unwrap()["generated"], false);

    let mut live_out = Vec::new();
    let live_code = generate_offer_codes(
        &OfferCodesGenerateOptions {
            iap_id: "6840493087".into(),
            offer_code_id: "oc-1".into(),
            count: 25,
            expiration_date: "2027-03-15".into(),
            environment: "production".into(),
            export_csv: Some(PathBuf::from("/tmp/codes.csv")),
            include_redeem_links: true,
            dry_run: false,
            yes: true,
            json: true,
        },
        &runner,
        &mut live_out,
    )
    .unwrap();
    assert_eq!(live_code, 0);
    let live_val: Value = serde_json::from_slice(&live_out).unwrap();
    assert_eq!(live_val["batchID"], "batch-9");
    assert_eq!(live_val["exportedCsv"], "/tmp/codes.csv");

    let mut exp_out = Vec::new();
    let exp_code = export_offer_codes(
        &OfferCodesExportOptions {
            iap_id: "6840493087".into(),
            offer_code_id: "oc-1".into(),
            batch_id: "batch-9".into(),
            path: PathBuf::from("/tmp/codes.csv"),
            include_redeem_links: true,
            json: false,
        },
        &runner,
        &mut exp_out,
    )
    .unwrap();
    assert_eq!(exp_code, 0);
}
