use std::io::Write;

use serde_json::{json, Value};

use crate::metadata::parser::{platform_to_asc, MetadataError};
use crate::metadata::sync::{helm_json, pick_version, HelmRunner};

#[derive(Debug, Clone)]
pub struct SubmitVersionOptions {
    pub app_id: String,
    pub platforms: Vec<String>,
    pub version: Option<String>,
    pub attach_event: Option<String>,
    pub dry_run: bool,
    pub yes: bool,
    pub json: bool,
}

#[derive(Debug, Clone)]
pub struct SubmitEventOptions {
    pub app_id: String,
    pub event_id: String,
    pub platform: String,
    pub dry_run: bool,
    pub yes: bool,
    pub json: bool,
}

#[derive(Debug, Clone)]
pub struct SubmitNominationOptions {
    pub app_id: String,
    pub nomination_id: String,
    pub dry_run: bool,
    pub yes: bool,
    pub json: bool,
}

fn find_draft_submission_id(
    runner: &dyn HelmRunner,
    app_id: &str,
    asc_platform: &str,
) -> Result<Option<String>, MetadataError> {
    let subs = helm_json(
        runner,
        &[
            "apps".to_string(),
            app_id.to_string(),
            "submissions".to_string(),
            "--platform".to_string(),
            asc_platform.to_string(),
            "--state".to_string(),
            "readyForReview".to_string(),
        ],
    )?;
    let arr = match subs.as_array() {
        Some(a) => a,
        None => subs
            .get("submissions")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    };
    let id = arr.iter().find_map(|s| {
        s.get("submissionID")
            .or_else(|| s.get("id"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });
    Ok(id)
}

fn extract_submission_id(val: &Value) -> Option<String> {
    val.get("submissionID")
        .or_else(|| val.get("id"))
        .or_else(|| {
            val.get("submission")
                .and_then(|s| s.get("submissionID").or_else(|| s.get("id")))
        })
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn submit_version(
    opts: &SubmitVersionOptions,
    runner: &dyn HelmRunner,
    out: &mut dyn Write,
) -> Result<i32, MetadataError> {
    let is_live = opts.yes && !opts.dry_run;
    let mut results = Vec::new();

    for platform in &opts.platforms {
        let asc_platform = platform_to_asc(platform);
        let ver_list = helm_json(
            runner,
            &[
                "apps".to_string(),
                opts.app_id.clone(),
                "versions".to_string(),
                "--platform".to_string(),
                asc_platform.to_string(),
            ],
        )?;
        let versions = match ver_list.as_array() {
            Some(a) => a.as_slice(),
            None => ver_list
                .get("versions")
                .and_then(|v| v.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        };
        let (picked, is_editable) = pick_version(versions, opts.version.as_deref());
        let Some(ver) = picked else {
            let label = opts.version.as_deref().unwrap_or("any editable");
            return Err(MetadataError::Validation(format!(
                "No {asc_platform} version matching '{label}' found for app {}",
                opts.app_id
            )));
        };
        if !is_editable {
            let ver_str = ver
                .get("versionString")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            let state = ver.get("state").and_then(|v| v.as_str()).unwrap_or("?");
            return Err(MetadataError::Validation(format!(
                "{asc_platform} v{ver_str} is {state} (not editable for submission)"
            )));
        }

        let ver_id = ver
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| MetadataError::Validation("version missing id".to_string()))?;
        let ver_str = ver
            .get("versionString")
            .and_then(|v| v.as_str())
            .unwrap_or("?");

        let detail = helm_json(
            runner,
            &[
                "version".to_string(),
                ver_id.to_string(),
                "show".to_string(),
            ],
        )?;
        let active_build_id = detail
            .get("activeBuildID")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if active_build_id.is_empty() {
            return Err(MetadataError::Validation(format!(
                "{asc_platform} v{ver_str} ({ver_id}) has no active build attached"
            )));
        }
        let release_type = detail
            .get("releaseType")
            .and_then(|v| v.as_str())
            .unwrap_or("UNKNOWN");

        let existing_sub = find_draft_submission_id(runner, &opts.app_id, asc_platform)?;

        let mut planned_steps = Vec::new();
        if let Some(ref sid) = existing_sub {
            planned_steps.push(format!("reuse draft submission {sid}"));
        } else {
            planned_steps.push(format!(
                "helm-asc apps {} submissions create --platform {asc_platform}",
                opts.app_id
            ));
        }
        planned_steps.push(format!(
            "helm-asc submission <SUB_ID> add-version --version {ver_id} --yes"
        ));
        if let Some(ref ev) = opts.attach_event {
            planned_steps.push(format!(
                "helm-asc submission <SUB_ID> add-event --event {ev}"
            ));
        }
        planned_steps.push("helm-asc submission <SUB_ID> submit --yes".to_string());

        if !is_live {
            results.push(json!({
                "platform": asc_platform,
                "versionId": ver_id,
                "versionString": ver_str,
                "activeBuildID": active_build_id,
                "releaseType": release_type,
                "existingDraftSubmissionID": existing_sub,
                "attachEventID": opts.attach_event,
                "submitted": false,
                "dryRun": true,
                "plannedSteps": planned_steps,
            }));
            continue;
        }

        let sub_id = match existing_sub {
            Some(sid) => sid,
            None => {
                let created = helm_json(
                    runner,
                    &[
                        "apps".to_string(),
                        opts.app_id.clone(),
                        "submissions".to_string(),
                        "create".to_string(),
                        "--platform".to_string(),
                        asc_platform.to_string(),
                    ],
                )?;
                extract_submission_id(&created).ok_or_else(|| {
                    MetadataError::Validation(format!(
                        "helm-asc submissions create did not return a submission ID: {created}"
                    ))
                })?
            }
        };

        helm_json(
            runner,
            &[
                "submission".to_string(),
                sub_id.clone(),
                "add-version".to_string(),
                "--version".to_string(),
                ver_id.to_string(),
                "--yes".to_string(),
            ],
        )?;

        if let Some(ref ev) = opts.attach_event {
            helm_json(
                runner,
                &[
                    "submission".to_string(),
                    sub_id.clone(),
                    "add-event".to_string(),
                    "--event".to_string(),
                    ev.clone(),
                ],
            )?;
        }

        helm_json(
            runner,
            &[
                "submission".to_string(),
                sub_id.clone(),
                "submit".to_string(),
                "--yes".to_string(),
            ],
        )?;

        results.push(json!({
            "platform": asc_platform,
            "versionId": ver_id,
            "versionString": ver_str,
            "activeBuildID": active_build_id,
            "releaseType": release_type,
            "submissionID": sub_id,
            "attachEventID": opts.attach_event,
            "submitted": true,
            "dryRun": false,
        }));
    }

    if opts.json {
        let payload = json!({
            "appID": opts.app_id,
            "dryRun": !is_live,
            "versions": results,
        });
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
    } else {
        for r in &results {
            let plat = r["platform"].as_str().unwrap_or("?");
            let ver = r["versionString"].as_str().unwrap_or("?");
            let vid = r["versionId"].as_str().unwrap_or("?");
            let bid = r["activeBuildID"].as_str().unwrap_or("?");
            let rtype = r["releaseType"].as_str().unwrap_or("?");
            if is_live {
                let sid = r["submissionID"].as_str().unwrap_or("?");
                let _ = writeln!(
                    out,
                    "SUBMITTED {plat} v{ver} ({vid}) build={bid} releaseType={rtype} submission={sid}"
                );
            } else {
                let _ = writeln!(
                    out,
                    "DRY-RUN {plat} v{ver} ({vid}) build={bid} releaseType={rtype}"
                );
                if let Some(steps) = r["plannedSteps"].as_array() {
                    for step in steps {
                        if let Some(s) = step.as_str() {
                            let _ = writeln!(out, "  - {s}");
                        }
                    }
                }
            }
        }
        if !is_live {
            let _ = writeln!(
                out,
                "\nRe-run with --yes (and without --dry-run) to submit."
            );
        }
    }

    Ok(0)
}

pub fn submit_event(
    opts: &SubmitEventOptions,
    runner: &dyn HelmRunner,
    out: &mut dyn Write,
) -> Result<i32, MetadataError> {
    let is_live = opts.yes && !opts.dry_run;
    let asc_platform = platform_to_asc(&opts.platform);

    let readiness = helm_json(
        runner,
        &[
            "inAppEvent".to_string(),
            opts.event_id.clone(),
            "readiness".to_string(),
        ],
    )?;
    let is_ready = readiness
        .get("isReady")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let checks = readiness
        .get("checks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let complete_count = checks
        .iter()
        .filter(|c| c.get("isComplete").and_then(|v| v.as_bool()) == Some(true))
        .count();
    let incomplete: Vec<String> = checks
        .iter()
        .filter(|c| c.get("isComplete").and_then(|v| v.as_bool()) != Some(true))
        .filter_map(|c| c.get("id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();

    if !is_ready {
        let missing = if incomplete.is_empty() {
            "unknown checks".to_string()
        } else {
            incomplete.join(", ")
        };
        if opts.json {
            let payload = json!({
                "appID": opts.app_id,
                "eventID": opts.event_id,
                "platform": asc_platform,
                "isReady": false,
                "completeChecks": complete_count,
                "totalChecks": checks.len(),
                "incompleteChecks": incomplete,
                "dryRun": !is_live,
                "submitted": false,
            });
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        } else {
            let _ = writeln!(
                out,
                "In-App Event {} is NOT ready ({complete_count}/{} complete). Missing: {missing}",
                opts.event_id,
                checks.len()
            );
        }
        return Ok(1);
    }

    let planned_steps = vec![
        format!(
            "helm-asc apps {} submissions create --platform {asc_platform}",
            opts.app_id
        ),
        format!(
            "helm-asc submission <SUB_ID> add-event --event {}",
            opts.event_id
        ),
        "helm-asc submission <SUB_ID> submit --yes".to_string(),
    ];

    if !is_live {
        if opts.json {
            let payload = json!({
                "appID": opts.app_id,
                "eventID": opts.event_id,
                "platform": asc_platform,
                "isReady": true,
                "completeChecks": complete_count,
                "totalChecks": checks.len(),
                "dryRun": true,
                "submitted": false,
                "plannedSteps": planned_steps,
            });
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        } else {
            let _ = writeln!(
                out,
                "DRY-RUN In-App Event {} is READY ({complete_count}/{} checks complete).",
                opts.event_id,
                checks.len()
            );
            for step in &planned_steps {
                let _ = writeln!(out, "  - {step}");
            }
            let _ = writeln!(
                out,
                "\nRe-run with --yes (and without --dry-run) to submit."
            );
        }
        return Ok(0);
    }

    let created = helm_json(
        runner,
        &[
            "apps".to_string(),
            opts.app_id.clone(),
            "submissions".to_string(),
            "create".to_string(),
            "--platform".to_string(),
            asc_platform.to_string(),
        ],
    )?;
    let sub_id = extract_submission_id(&created).ok_or_else(|| {
        MetadataError::Validation(format!(
            "helm-asc submissions create did not return a submission ID: {created}"
        ))
    })?;

    helm_json(
        runner,
        &[
            "submission".to_string(),
            sub_id.clone(),
            "add-event".to_string(),
            "--event".to_string(),
            opts.event_id.clone(),
        ],
    )?;

    helm_json(
        runner,
        &[
            "submission".to_string(),
            sub_id.clone(),
            "submit".to_string(),
            "--yes".to_string(),
        ],
    )?;

    if opts.json {
        let payload = json!({
            "appID": opts.app_id,
            "eventID": opts.event_id,
            "platform": asc_platform,
            "isReady": true,
            "submissionID": sub_id,
            "dryRun": false,
            "submitted": true,
        });
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
    } else {
        let _ = writeln!(
            out,
            "SUBMITTED In-App Event {} via submission {sub_id} ({asc_platform})",
            opts.event_id
        );
    }
    Ok(0)
}

pub fn submit_nomination(
    opts: &SubmitNominationOptions,
    runner: &dyn HelmRunner,
    out: &mut dyn Write,
) -> Result<i32, MetadataError> {
    let is_live = opts.yes && !opts.dry_run;

    let shown = helm_json(
        runner,
        &[
            "nominations".to_string(),
            "show".to_string(),
            "--app-id".to_string(),
            opts.app_id.clone(),
            "--id".to_string(),
            opts.nomination_id.clone(),
        ],
    )?;

    let issues: Vec<String> = shown
        .get("submissionIssues")
        .and_then(|m| m.get(&opts.nomination_id))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string())
                })
                .collect()
        })
        .unwrap_or_default();

    let nomination = shown
        .get("nominations")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|n| n.get("id").and_then(|v| v.as_str()) == Some(&opts.nomination_id))
                .or_else(|| arr.first())
        })
        .cloned()
        .unwrap_or(Value::Null);

    let name = nomination
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("?");
    let state = nomination
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("?");

    if !issues.is_empty() {
        if opts.json {
            let payload = json!({
                "appID": opts.app_id,
                "nominationID": opts.nomination_id,
                "name": name,
                "state": state,
                "submissionIssues": issues,
                "dryRun": !is_live,
                "submitted": false,
            });
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        } else {
            let _ = writeln!(
                out,
                "Nomination {} ({name}) has submission issues: {}",
                opts.nomination_id,
                issues.join("; ")
            );
        }
        return Ok(1);
    }

    let dry_res = helm_json(
        runner,
        &[
            "nominations".to_string(),
            "submit".to_string(),
            "--app-id".to_string(),
            opts.app_id.clone(),
            "--id".to_string(),
            opts.nomination_id.clone(),
            "--dry-run".to_string(),
        ],
    )?;

    if !is_live {
        if opts.json {
            let payload = json!({
                "appID": opts.app_id,
                "nominationID": opts.nomination_id,
                "name": name,
                "state": state,
                "submissionIssues": [],
                "dryRun": true,
                "submitted": false,
                "helmPreview": dry_res,
            });
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        } else {
            let _ = writeln!(
                out,
                "DRY-RUN Featuring Nomination {} (\"{name}\", state={state}) passed validation with 0 issues.",
                opts.nomination_id
            );
            let _ = writeln!(
                out,
                "  - helm-asc nominations submit --app-id {} --id {} --yes",
                opts.app_id, opts.nomination_id
            );
            let _ = writeln!(
                out,
                "\nRe-run with --yes (and without --dry-run) to submit."
            );
        }
        return Ok(0);
    }

    let live_res = helm_json(
        runner,
        &[
            "nominations".to_string(),
            "submit".to_string(),
            "--app-id".to_string(),
            opts.app_id.clone(),
            "--id".to_string(),
            opts.nomination_id.clone(),
            "--yes".to_string(),
        ],
    )?;

    if opts.json {
        let payload = json!({
            "appID": opts.app_id,
            "nominationID": opts.nomination_id,
            "name": name,
            "state": "submitted",
            "submissionIssues": [],
            "dryRun": false,
            "submitted": true,
            "result": live_res,
        });
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
    } else {
        let _ = writeln!(
            out,
            "SUBMITTED Featuring Nomination {} (\"{name}\")",
            opts.nomination_id
        );
    }
    Ok(0)
}
