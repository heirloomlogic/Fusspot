use std::io::Write;

use serde_json::{json, Value};

use crate::asc::{AscError, AscTransport};

#[derive(Debug, Clone)]
pub struct ReleaseVersionOptions {
    pub app_id: String,
    pub platforms: Vec<String>,
    pub version: Option<String>,
    pub dry_run: bool,
    pub yes: bool,
    pub json: bool,
}

fn platform_to_api_enum(platform: &str) -> &'static str {
    match platform {
        "mac" | "macos" | "MAC_OS" => "MAC_OS",
        "tv" | "tvos" | "TV_OS" => "TV_OS",
        _ => "IOS",
    }
}

pub fn release_version(
    opts: &ReleaseVersionOptions,
    client: &dyn AscTransport,
    out: &mut dyn Write,
) -> Result<i32, AscError> {
    let is_live = opts.yes && !opts.dry_run;
    let target_enums: Vec<&'static str> = opts
        .platforms
        .iter()
        .map(|p| platform_to_api_enum(p))
        .collect();

    let path = format!("/v1/apps/{}/appStoreVersions", opts.app_id);
    let resp = client
        .call("GET", &path, None, &[("limit", "50")])?
        .ok_or_else(|| AscError::InvalidJson {
            path: path.clone(),
            detail: "empty response body".to_string(),
        })?;

    let all_versions = resp
        .get("data")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut matched = Vec::new();
    for item in all_versions {
        let attrs = item.get("attributes").unwrap_or(&Value::Null);
        let plat = attrs.get("platform").and_then(|v| v.as_str()).unwrap_or("");
        let ver_str = attrs
            .get("versionString")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let state = attrs
            .get("appStoreState")
            .or_else(|| attrs.get("appVersionState"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");

        if !target_enums.is_empty() && !target_enums.contains(&plat) {
            continue;
        }
        if let Some(ref want_ver) = opts.version {
            if ver_str != want_ver {
                continue;
            }
        }
        matched.push((
            id.to_string(),
            plat.to_string(),
            ver_str.to_string(),
            state.to_string(),
        ));
    }

    let pending: Vec<&(String, String, String, String)> = matched
        .iter()
        .filter(|(_, _, _, state)| state == "PENDING_DEVELOPER_RELEASE")
        .collect();

    if !is_live {
        let versions_json: Vec<Value> = matched
            .iter()
            .map(|(id, plat, ver, state)| {
                let is_pending = state == "PENDING_DEVELOPER_RELEASE";
                let payload = if is_pending {
                    json!({
                        "data": {
                            "type": "appStoreVersionReleaseRequests",
                            "relationships": {
                                "appStoreVersion": {
                                    "data": {
                                        "type": "appStoreVersions",
                                        "id": id
                                    }
                                }
                            }
                        }
                    })
                } else {
                    Value::Null
                };
                json!({
                    "id": id,
                    "platform": plat,
                    "versionString": ver,
                    "state": state,
                    "readyToRelease": is_pending,
                    "plannedRequest": payload,
                })
            })
            .collect();

        if opts.json {
            let out_val = json!({
                "appID": opts.app_id,
                "dryRun": true,
                "pendingCount": pending.len(),
                "versions": versions_json,
            });
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&out_val).unwrap_or_default()
            );
        } else {
            if matched.is_empty() {
                let _ = writeln!(
                    out,
                    "No matching App Store versions found for app {}.",
                    opts.app_id
                );
            } else {
                for (id, plat, ver, state) in &matched {
                    if state == "PENDING_DEVELOPER_RELEASE" {
                        let _ = writeln!(
                            out,
                            "DRY-RUN READY {plat} v{ver} ({id}) [{state}] -> would POST /v1/appStoreVersionReleaseRequests"
                        );
                    } else {
                        let _ = writeln!(
                            out,
                            "SKIP {plat} v{ver} ({id}) [{state}] (not in PENDING_DEVELOPER_RELEASE)"
                        );
                    }
                }
            }
            if !pending.is_empty() {
                let _ = writeln!(
                    out,
                    "\nRe-run with --yes (and without --dry-run) to release."
                );
            }
        }
        return Ok(0);
    }

    if pending.is_empty() {
        let summary = if matched.is_empty() {
            "no matching versions found".to_string()
        } else {
            matched
                .iter()
                .map(|(_, p, v, s)| format!("{p} v{v} [{s}]"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Err(AscError::Message(format!(
            "no versions in PENDING_DEVELOPER_RELEASE ({summary})"
        )));
    }

    let mut released = Vec::new();
    for (id, plat, ver, _) in pending {
        let body = json!({
            "data": {
                "type": "appStoreVersionReleaseRequests",
                "relationships": {
                    "appStoreVersion": {
                        "data": {
                            "type": "appStoreVersions",
                            "id": id
                        }
                    }
                }
            }
        });
        let created = client.call(
            "POST",
            "/v1/appStoreVersionReleaseRequests",
            Some(&body),
            &[],
        )?;
        let req_id = created
            .as_ref()
            .and_then(|v| v.get("data"))
            .and_then(|d| d.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        released.push(json!({
            "id": id,
            "platform": plat,
            "versionString": ver,
            "releaseRequestID": req_id,
            "released": true,
        }));
    }

    if opts.json {
        let out_val = json!({
            "appID": opts.app_id,
            "dryRun": false,
            "released": released,
        });
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&out_val).unwrap_or_default()
        );
    } else {
        for r in &released {
            let plat = r["platform"].as_str().unwrap_or("?");
            let ver = r["versionString"].as_str().unwrap_or("?");
            let id = r["id"].as_str().unwrap_or("?");
            let rid = r["releaseRequestID"].as_str().unwrap_or("?");
            let _ = writeln!(out, "RELEASED {plat} v{ver} ({id}) request={rid}");
        }
    }

    Ok(0)
}
