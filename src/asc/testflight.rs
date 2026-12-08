use std::collections::BTreeMap;
use std::io::Write;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{get_all, AscError, AscTransport};

const LOCALE: &str = "en-US";
const PROCESSING_TIMEOUT_SECS: u64 = 90 * 60;
const POLL_INTERVAL_SECS: u64 = 30;

pub fn asc_platform_name(platform: &str) -> Result<&'static str, AscError> {
    match platform {
        "ios" => Ok("IOS"),
        "tv" => Ok("TV_OS"),
        "mac" => Ok("MAC_OS"),
        other => Err(AscError::Message(format!(
            "unsupported TestFlight platform '{other}' (expected: ios, tv, mac)"
        ))),
    }
}

pub fn app_id(client: &dyn AscTransport, bundle_id: &str) -> Result<String, AscError> {
    let resp = client
        .call(
            "GET",
            "/v1/apps",
            None,
            &[
                ("filter[bundleId]", bundle_id),
                ("fields[apps]", "bundleId"),
            ],
        )?
        .ok_or_else(|| AscError::InvalidJson {
            path: "/v1/apps".to_string(),
            detail: "empty response body".to_string(),
        })?;
    let apps =
        resp.get("data")
            .and_then(|d| d.as_array())
            .ok_or_else(|| AscError::InvalidJson {
                path: "/v1/apps".to_string(),
                detail: "missing data array".to_string(),
            })?;
    let first = apps.first().ok_or_else(|| {
        AscError::Message(format!(
            "App Store Connect has no app with bundle ID {bundle_id}, or the key cannot see it."
        ))
    })?;
    first
        .get("id")
        .and_then(|id| id.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AscError::InvalidJson {
            path: "/v1/apps".to_string(),
            detail: "missing app id".to_string(),
        })
}

pub fn beta_group(
    client: &dyn AscTransport,
    app: &str,
    group_name: &str,
) -> Result<Value, AscError> {
    let groups = get_all(client, &format!("/v1/apps/{app}/betaGroups"), &[])?;
    for group in groups {
        let name = group
            .pointer("/attributes/name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if name == group_name {
            return Ok(group);
        }
    }
    Err(AscError::Message(format!(
        "no beta group named \"{group_name}\". Set BETA_GROUP."
    )))
}

pub fn what_to_test(
    client: &dyn AscTransport,
    app: &str,
    override_text: Option<&str>,
) -> Result<String, AscError> {
    if let Some(text) = override_text.map(str::trim).filter(|t| !t.is_empty()) {
        return Ok(text.to_string());
    }
    let builds = client
        .call(
            "GET",
            "/v1/builds",
            None,
            &[
                ("filter[app]", app),
                ("sort", "-uploadedDate"),
                ("limit", "20"),
                ("include", "betaBuildLocalizations"),
            ],
        )?
        .unwrap_or(Value::Null);

    if let Some(included) = builds.get("included").and_then(|v| v.as_array()) {
        for item in included {
            let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let locale = item
                .pointer("/attributes/locale")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let whats_new = item
                .pointer("/attributes/whatsNew")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if item_type == "betaBuildLocalizations" && locale == LOCALE && !whats_new.is_empty() {
                return Ok(whats_new.to_string());
            }
        }
    }
    Err(AscError::Message(
        "no earlier build has What to Test. Set WHAT_TO_TEST to tell testers what to try."
            .to_string(),
    ))
}

pub fn preflight(
    client: &dyn AscTransport,
    bundle_id: &str,
    version: &str,
    platforms: &[String],
    group_name: &str,
    what_to_test_override: Option<&str>,
    out: &mut dyn Write,
) -> Result<(), AscError> {
    for p in platforms {
        asc_platform_name(p)?;
    }
    let app = app_id(client, bundle_id)?;
    let group = beta_group(client, &app, group_name)?;
    let is_internal = group
        .pointer("/attributes/isInternalGroup")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let resolved_name = group
        .pointer("/attributes/name")
        .and_then(|v| v.as_str())
        .unwrap_or(group_name);
    if is_internal {
        return Err(AscError::Message(format!(
            "\"{resolved_name}\" is an internal group; Beta App Review is for external groups."
        )));
    }
    let notes = what_to_test(client, &app, what_to_test_override)?;
    let public_enabled = group
        .pointer("/attributes/publicLinkEnabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let link = if public_enabled {
        group
            .pointer("/attributes/publicLink")
            .and_then(|v| v.as_str())
            .unwrap_or("off")
    } else {
        "off"
    };
    let first_line: String = notes
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(100)
        .collect();
    let _ = writeln!(
        out,
        "App Store Connect: app {app}, group \"{resolved_name}\" (public link {link}), version {version}."
    );
    let _ = writeln!(out, "What to Test: {first_line}");
    Ok(())
}

pub fn next_build(client: &dyn AscTransport, bundle_id: &str) -> Result<u64, AscError> {
    let app = app_id(client, bundle_id)?;
    let builds = get_all(
        client,
        "/v1/builds",
        &[
            ("filter[app]", &app),
            ("fields[builds]", "version"),
            ("limit", "200"),
        ],
    )?;
    let max_num = builds
        .iter()
        .filter_map(|b| b.pointer("/attributes/version").and_then(|v| v.as_str()))
        .filter_map(|s| s.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    Ok(max_num + 1)
}

fn processed_build(
    client: &dyn AscTransport,
    app: &str,
    version: &str,
    number: u64,
    asc_platform: &str,
) -> Result<Option<Value>, AscError> {
    let num_str = number.to_string();
    let resp = client
        .call(
            "GET",
            "/v1/builds",
            None,
            &[
                ("filter[app]", app),
                ("filter[version]", &num_str),
                ("filter[preReleaseVersion.version]", version),
                ("filter[preReleaseVersion.platform]", asc_platform),
                ("fields[builds]", "processingState"),
            ],
        )?
        .unwrap_or(Value::Null);
    Ok(resp
        .get("data")
        .and_then(|d| d.as_array())
        .and_then(|arr| arr.first())
        .cloned())
}

#[allow(clippy::too_many_arguments)]
pub fn distribute(
    client: &dyn AscTransport,
    bundle_id: &str,
    version: &str,
    build_number: u64,
    platforms: &[String],
    group_name: &str,
    what_to_test_override: Option<&str>,
    out: &mut dyn Write,
) -> Result<(), AscError> {
    distribute_with_timing(
        client,
        bundle_id,
        version,
        build_number,
        platforms,
        group_name,
        what_to_test_override,
        Duration::from_secs(PROCESSING_TIMEOUT_SECS),
        Duration::from_secs(POLL_INTERVAL_SECS),
        out,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn distribute_with_timing(
    client: &dyn AscTransport,
    bundle_id: &str,
    version: &str,
    build_number: u64,
    platforms: &[String],
    group_name: &str,
    what_to_test_override: Option<&str>,
    timeout: Duration,
    poll_interval: Duration,
    out: &mut dyn Write,
) -> Result<(), AscError> {
    let app = app_id(client, bundle_id)?;
    let group = beta_group(client, &app, group_name)?;
    let group_id = group
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AscError::InvalidJson {
            path: format!("/v1/apps/{app}/betaGroups"),
            detail: "missing group id".to_string(),
        })?
        .to_string();
    let resolved_group_name = group
        .pointer("/attributes/name")
        .and_then(|v| v.as_str())
        .unwrap_or(group_name)
        .to_string();
    let notes = what_to_test(client, &app, what_to_test_override)?;

    let mut waiting: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut ordered_asc_platforms = Vec::new();
    for p in platforms {
        let asc_p = asc_platform_name(p)?.to_string();
        if let std::collections::btree_map::Entry::Vacant(e) = waiting.entry(asc_p.clone()) {
            ordered_asc_platforms.push(asc_p);
            e.insert(None);
        }
    }

    let deadline = Instant::now() + timeout;
    let _ = writeln!(
        out,
        "Waiting for App Store Connect to process {version} ({build_number}): {}. This usually takes 5 to 30 minutes.",
        ordered_asc_platforms.join(", ")
    );

    loop {
        for platform in &ordered_asc_platforms {
            if waiting.get(platform).and_then(|v| v.as_ref()).is_some() {
                continue;
            }
            let build = processed_build(client, &app, version, build_number, platform)?;
            let state = build
                .as_ref()
                .and_then(|b| b.pointer("/attributes/processingState"))
                .and_then(|v| v.as_str())
                .unwrap_or("NOT YET VISIBLE");

            if state == "FAILED" || state == "INVALID" {
                return Err(AscError::Message(format!(
                    "{platform} build {build_number} is {state}. Apple emails the reason to the account holder."
                )));
            }
            if state == "VALID" {
                let id = build
                    .as_ref()
                    .and_then(|b| b.get("id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| AscError::InvalidJson {
                        path: "/v1/builds".to_string(),
                        detail: "missing build id".to_string(),
                    })?
                    .to_string();
                waiting.insert(platform.clone(), Some(id));
                let _ = writeln!(out, "  {platform}: processed");
            }
        }
        if waiting.values().all(Option::is_some) {
            break;
        }
        if Instant::now() > deadline {
            return Err(AscError::Message(format!(
                "builds still processing after {} minutes. Run `fuss testflight {build_number}` later to finish.",
                timeout.as_secs() / 60
            )));
        }
        thread::sleep(poll_interval);
    }

    let mut problems = Vec::new();
    for platform in &ordered_asc_platforms {
        let build = waiting
            .get(platform)
            .and_then(|v| v.as_deref())
            .expect("all platforms processed");

        let locs = client
            .call(
                "GET",
                &format!("/v1/builds/{build}/betaBuildLocalizations"),
                None,
                &[],
            )?
            .unwrap_or(Value::Null);
        let existing_id = locs
            .get("data")
            .and_then(|d| d.as_array())
            .and_then(|arr| {
                arr.iter().find(|l| {
                    l.pointer("/attributes/locale").and_then(|v| v.as_str()) == Some(LOCALE)
                })
            })
            .and_then(|l| l.get("id"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        if let Some(loc_id) = existing_id {
            let body = json!({
                "data": {
                    "type": "betaBuildLocalizations",
                    "id": loc_id,
                    "attributes": { "whatsNew": notes },
                }
            });
            client.call(
                "PATCH",
                &format!("/v1/betaBuildLocalizations/{loc_id}"),
                Some(&body),
                &[],
            )?;
        } else {
            let body = json!({
                "data": {
                    "type": "betaBuildLocalizations",
                    "attributes": { "locale": LOCALE, "whatsNew": notes },
                    "relationships": {
                        "build": { "data": { "type": "builds", "id": build } }
                    }
                }
            });
            client.call("POST", "/v1/betaBuildLocalizations", Some(&body), &[])?;
        }

        let group_body = json!({
            "data": [{ "type": "builds", "id": build }]
        });
        client.call(
            "POST",
            &format!("/v1/betaGroups/{group_id}/relationships/builds"),
            Some(&group_body),
            &[],
        )?;

        let review_body = json!({
            "data": {
                "type": "betaAppReviewSubmissions",
                "relationships": {
                    "build": { "data": { "type": "builds", "id": build } }
                }
            }
        });
        match client.call(
            "POST",
            "/v1/betaAppReviewSubmissions",
            Some(&review_body),
            &[],
        ) {
            Ok(_) => {
                let _ = writeln!(
                    out,
                    "  {platform}: in {resolved_group_name}, submitted for Beta App Review"
                );
            }
            Err(err @ AscError::Api { .. }) => {
                problems.push(format!("{platform}: {err}"));
            }
            Err(err) => return Err(err),
        }
    }

    if !problems.is_empty() {
        return Err(AscError::Message(format!(
            "added to the group, but review submission failed:\n  {}",
            problems.join("\n  ")
        )));
    }

    let _ = writeln!(
        out,
        "Done. Testers get the builds when Beta App Review approves them, usually within a day."
    );
    Ok(())
}
