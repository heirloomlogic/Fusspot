use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::process::Command;

use serde_json::{Map, Value};
use similar::TextDiff;

use super::parser::{
    field_flag, platform_label, platform_to_asc, LocaleMetadata, MetadataError, ParsedStoreDocs,
    ORDERED_FIELDS, SHARED_APP_INFO_FIELDS,
};

const EDITABLE_STATES: &[&str] = &[
    "PREPARE_FOR_SUBMISSION",
    "DEVELOPER_REJECTED",
    "REJECTED",
    "METADATA_REJECTED",
    "INVALID_BINARY",
];
const MIN_ASC_SCREENSHOTS: usize = 8;

pub trait HelmRunner {
    fn run_helm(&self, args: &[String]) -> Result<String, MetadataError>;
}

pub struct RealHelmRunner;

impl RealHelmRunner {
    pub fn ensure_installed() -> Result<(), MetadataError> {
        let found = Command::new("which")
            .arg("helm-asc")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !found {
            return Err(MetadataError::Validation(
                "helm-asc not found in PATH".to_string(),
            ));
        }
        Ok(())
    }
}

impl HelmRunner for RealHelmRunner {
    fn run_helm(&self, args: &[String]) -> Result<String, MetadataError> {
        let mut full_args = args.to_vec();
        full_args.push("--agent".to_string());
        let output = Command::new("helm-asc")
            .args(&full_args)
            .output()
            .map_err(|e| MetadataError::Validation(format!("failed to invoke helm-asc: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            let prefix: Vec<&str> = args.iter().take(5).map(String::as_str).collect();
            return Err(MetadataError::Validation(format!(
                "command failed ({}): helm-asc {}: {detail}",
                output.status,
                prefix.join(" ")
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

pub fn helm_json(runner: &dyn HelmRunner, args: &[String]) -> Result<Value, MetadataError> {
    let raw = runner.run_helm(args)?;
    let preview: Vec<&str> = args.iter().take(4).map(String::as_str).collect();
    let data: Value = serde_json::from_str(&raw).map_err(|e| {
        MetadataError::Validation(format!(
            "helm-asc returned non-JSON for {}: {e}",
            preview.join(" ")
        ))
    })?;
    if let Some(err) = data.get("error") {
        let msg = err
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| err.to_string());
        return Err(MetadataError::Validation(format!(
            "helm-asc error for {}: {msg}",
            preview.join(" ")
        )));
    }
    Ok(data)
}

fn normalize_value(value: Option<&str>) -> String {
    value.unwrap_or("").replace("\r\n", "\n").trim().to_string()
}

pub fn compute_field_changes(
    desired: &LocaleMetadata,
    live_values: Option<&Map<String, Value>>,
) -> Vec<(String, String, String)> {
    let mut changes = Vec::new();
    let desired_map = desired.as_field_map();
    for field_name in ORDERED_FIELDS {
        let Some(raw_new) = desired_map.get(field_name) else {
            continue;
        };
        let new_val = normalize_value(Some(raw_new));
        let raw_old = live_values
            .and_then(|m| m.get(field_name))
            .and_then(|v| v.as_str());
        let old_val = normalize_value(raw_old);
        if old_val != new_val {
            changes.push((field_name.to_string(), old_val, new_val));
        }
    }
    changes
}

pub fn pick_version<'a>(
    versions: &'a [Value],
    target_version: Option<&str>,
) -> (Option<&'a Value>, bool) {
    let is_editable = |v: &Value| {
        v.get("state")
            .and_then(|s| s.as_str())
            .is_some_and(|s| EDITABLE_STATES.contains(&s))
    };

    if let Some(target) = target_version {
        let chosen = versions
            .iter()
            .find(|v| v.get("versionString").and_then(|s| s.as_str()) == Some(target));
        return match chosen {
            Some(v) => (Some(v), is_editable(v)),
            None => (None, false),
        };
    }

    if let Some(editable) = versions.iter().find(|v| is_editable(v)) {
        return (Some(editable), true);
    }
    (versions.first(), false)
}

fn format_diff(field_name: &str, old_val: &str, new_val: &str) -> Vec<String> {
    let scope = if SHARED_APP_INFO_FIELDS.contains(&field_name) {
        " [shared appInfo]"
    } else {
        ""
    };
    let old_len = old_val.chars().count();
    let new_len = new_val.chars().count();

    if !old_val.contains('\n') && !new_val.contains('\n') {
        return vec![
            format!("    {field_name}{scope} ({old_len} -> {new_len} chars):"),
            format!("      - {old_val:?}"),
            format!("      + {new_val:?}"),
        ];
    }

    let mut lines = vec![format!(
        "    {field_name}{scope} ({old_len} -> {new_len} chars):"
    )];
    let diff = TextDiff::from_lines(old_val, new_val);
    let unified = diff
        .unified_diff()
        .context_radius(1)
        .header("asc", "docs")
        .to_string();
    for line in unified.lines().skip(2) {
        lines.push(format!("      {line}"));
    }
    lines
}

fn audit_asc_assets_and_readiness(
    runner: &dyn HelmRunner,
    ver_id: &str,
    ver_str: &str,
    asc_platform: &str,
    primary_loc_values: Option<&Map<String, Value>>,
    out: &mut dyn Write,
) -> (usize, usize) {
    let mut errors = 0usize;
    let mut warnings = 0usize;

    let ver_details = helm_json(
        runner,
        &[
            "version".to_string(),
            ver_id.to_string(),
            "show".to_string(),
        ],
    )
    .ok();
    if let Some(Value::Object(map)) = ver_details {
        let active_build = map
            .get("activeBuildID")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if active_build.is_empty() {
            let _ = writeln!(
                out,
                "  ASC WARN  no build attached to {asc_platform} v{ver_str} yet"
            );
            warnings += 1;
        }
    }

    if let Some(loc_vals) = primary_loc_values {
        let support_url = normalize_value(loc_vals.get("supportURL").and_then(|v| v.as_str()));
        if support_url.is_empty() {
            let _ = writeln!(out, "  ASC WARN  en-US supportURL is empty");
            warnings += 1;
        }
        let privacy_url =
            normalize_value(loc_vals.get("privacyPolicyURL").and_then(|v| v.as_str()));
        if privacy_url.is_empty() {
            let _ = writeln!(out, "  ASC WARN  en-US privacyPolicyURL is empty");
            warnings += 1;
        }
    }

    match helm_json(
        runner,
        &[
            "version".to_string(),
            ver_id.to_string(),
            "screenshots".to_string(),
        ],
    ) {
        Err(exc) => {
            let _ = writeln!(out, "  ASC WARN  could not inspect screenshots: {exc}");
            warnings += 1;
        }
        Ok(shots) => {
            if let Some(sets) = shots.get("sets").and_then(|v| v.as_array()) {
                let en_sets: Vec<&Value> = sets
                    .iter()
                    .filter(|s| {
                        s.get("locale").and_then(|v| v.as_str()) == Some("en-US")
                            && !s
                                .get("displayType")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_ascii_lowercase()
                                .contains("watch")
                    })
                    .collect();

                if en_sets.is_empty() {
                    let _ = writeln!(
                        out,
                        "  ASC ERR   en-US has 0 screenshot sets uploaded on {asc_platform} v{ver_str}"
                    );
                    errors += 1;
                } else {
                    for s in en_sets {
                        let dtype = s.get("displayType").and_then(|v| v.as_str()).unwrap_or("?");
                        let count = s
                            .get("itemIDs")
                            .and_then(|v| v.as_array())
                            .map(Vec::len)
                            .unwrap_or(0);
                        if count == 0 {
                            let _ = writeln!(
                                out,
                                "  ASC ERR   en-US {dtype}: 0/{MIN_ASC_SCREENSHOTS} screenshots uploaded"
                            );
                            errors += 1;
                        } else if count < MIN_ASC_SCREENSHOTS {
                            let _ = writeln!(
                                out,
                                "  ASC WARN  en-US {dtype}: {count}/{MIN_ASC_SCREENSHOTS} screenshots (aim for {MIN_ASC_SCREENSHOTS}–10 with keyword-aligned captions)"
                            );
                            warnings += 1;
                        } else {
                            let _ = writeln!(
                                out,
                                "  ASC OK    en-US {dtype}: {count} screenshots uploaded"
                            );
                        }
                    }
                }
            }
        }
    }

    match helm_json(
        runner,
        &[
            "version".to_string(),
            ver_id.to_string(),
            "previews".to_string(),
        ],
    ) {
        Err(exc) => {
            let _ = writeln!(
                out,
                "  ASC WARN  could not inspect App Preview videos: {exc}"
            );
            warnings += 1;
        }
        Ok(previews) => {
            if let Some(items) = previews.get("items").and_then(|v| v.as_array()) {
                let en_previews: Vec<&Value> = items
                    .iter()
                    .filter(|p| p.get("locale").and_then(|v| v.as_str()) == Some("en-US"))
                    .collect();
                if en_previews.is_empty() {
                    let _ = writeln!(
                        out,
                        "  ASC WARN  en-US has 0 App Preview videos on {asc_platform} v{ver_str} (aim for a ~15s muted preview or record deferral in LAUNCH-PLAN.md)"
                    );
                    warnings += 1;
                } else {
                    let mut by_type: BTreeMap<&str, usize> = BTreeMap::new();
                    for p in en_previews {
                        let dtype = p.get("displayType").and_then(|v| v.as_str()).unwrap_or("?");
                        *by_type.entry(dtype).or_insert(0) += 1;
                    }
                    let summary: Vec<String> =
                        by_type.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    let _ = writeln!(
                        out,
                        "  ASC OK    en-US App Preview videos: {}",
                        summary.join(", ")
                    );
                }
            }
        }
    }

    (errors, warnings)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataAction {
    Diff,
    Sync,
}

#[allow(clippy::too_many_arguments)]
pub fn run_diff_or_sync(
    action: MetadataAction,
    docs: &ParsedStoreDocs,
    platforms: &[String],
    locales: &[String],
    app_id: &str,
    target_version: Option<&str>,
    dry_run: bool,
    check: bool,
    strict: bool,
    check_assets: bool,
    runner: &dyn HelmRunner,
    out: &mut dyn Write,
) -> Result<i32, MetadataError> {
    if app_id.trim().is_empty() {
        return Err(MetadataError::Validation(
            "Missing App Store Connect app ID: pass --app-id <id> or set ASC_APP_ID.".to_string(),
        ));
    }

    let mut has_drift = false;
    let mut total_asset_errors = 0usize;
    let mut total_asset_warnings = 0usize;
    let mut synced_shared: BTreeSet<(String, String)> = BTreeSet::new();

    for platform in platforms {
        let asc_platform = platform_to_asc(platform);
        let versions_val = helm_json(
            runner,
            &[
                "apps".to_string(),
                app_id.to_string(),
                "versions".to_string(),
                "--platform".to_string(),
                asc_platform.to_string(),
            ],
        )?;
        let versions = versions_val
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                MetadataError::Validation(format!(
                    "No {asc_platform} versions found for app {app_id} in App Store Connect."
                ))
            })?;

        let (version_opt, is_editable) = pick_version(versions, target_version);
        let version = version_opt.ok_or_else(|| {
            MetadataError::Validation(format!(
                "No {asc_platform} version matching '{}' found in App Store Connect.",
                target_version.unwrap_or("")
            ))
        })?;

        let ver_id = version
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| MetadataError::Validation("missing version id".to_string()))?;
        let ver_str = version
            .get("versionString")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let ver_state = version.get("state").and_then(|v| v.as_str()).unwrap_or("?");

        let wn_note = match docs.whats_new_versions.get(platform) {
            Some(wn_ver) => {
                let label_head = platform_label(platform)
                    .split('/')
                    .next()
                    .unwrap_or(platform);
                format!(" | What's New from Docs/SUBMISSION.md ({label_head} {wn_ver})")
            }
            None => String::new(),
        };

        let _ = writeln!(
            out,
            "=== {asc_platform} v{ver_str} [{ver_state}] ({ver_id}){wn_note} ==="
        );

        if action == MetadataAction::Sync && !is_editable {
            let hint = format!(
                "helm-asc apps {app_id} versions create --platform {asc_platform} --version-string <next-version>"
            );
            if dry_run {
                let _ = writeln!(
                    out,
                    "  NOTE: version {ver_str} is {ver_state} (not editable). Create a draft before live sync: {hint}"
                );
            } else {
                return Err(MetadataError::Validation(format!(
                    "{asc_platform} version {ver_str} is {ver_state} (not editable). Create an editable draft version first:\n  {hint}"
                )));
            }
        } else if action == MetadataAction::Diff && !is_editable {
            let _ = writeln!(
                out,
                "  NOTE: read-only comparison against {ver_state} version {ver_str} (create an editable draft before running sync)."
            );
        }

        let loc_listing = helm_json(
            runner,
            &[
                "version".to_string(),
                ver_id.to_string(),
                "localizations".to_string(),
            ],
        )?;
        let mut live_locs: BTreeMap<String, String> = BTreeMap::new();
        if let Some(items) = loc_listing.get("localizations").and_then(|v| v.as_array()) {
            for item in items {
                if let (Some(loc), Some(id)) = (
                    item.get("locale").and_then(|v| v.as_str()),
                    item.get("id").and_then(|v| v.as_str()),
                ) {
                    live_locs.insert(loc.to_string(), id.to_string());
                }
            }
        }

        let mut primary_loc_values: Option<Map<String, Value>> = None;

        for locale in locales {
            let key = (platform.clone(), locale.clone());
            let desired = docs.entries.get(&key).ok_or_else(|| {
                MetadataError::Validation(format!(
                    "Locale '{locale}' not found in STORE-LISTING.md (available: {})",
                    docs.locales.join(", ")
                ))
            })?;

            if !live_locs.contains_key(locale) {
                has_drift = true;
                let desired_fields = desired.as_field_map();
                let mut summary_parts = Vec::new();
                for field_name in ORDERED_FIELDS {
                    if let Some(val) = desired_fields.get(field_name) {
                        summary_parts.push(format!("{field_name}={}", val.chars().count()));
                    }
                }
                let _ = writeln!(
                    out,
                    "  CREATE {locale} (missing in ASC): {}",
                    summary_parts.join(", ")
                );
                if action == MetadataAction::Sync {
                    let mut cmd = vec![
                        "version".to_string(),
                        ver_id.to_string(),
                        "localizations".to_string(),
                        "create".to_string(),
                        "--locale".to_string(),
                        locale.clone(),
                    ];
                    for field_name in ORDERED_FIELDS {
                        let Some(val) = desired_fields.get(field_name) else {
                            continue;
                        };
                        if SHARED_APP_INFO_FIELDS.contains(&field_name)
                            && synced_shared.contains(&(locale.clone(), field_name.to_string()))
                        {
                            continue;
                        }
                        if let Some(flag) = field_flag(field_name) {
                            cmd.push(flag.to_string());
                            cmd.push(val.clone());
                        }
                    }
                    if dry_run {
                        cmd.push("--dry-run".to_string());
                    }
                    if dry_run && !is_editable {
                        let _ = writeln!(
                            out,
                            "    -> DRY-RUN PLAN (needs editable draft): CREATE {locale}"
                        );
                    } else {
                        helm_json(runner, &cmd)?;
                        if !dry_run {
                            for sf in SHARED_APP_INFO_FIELDS {
                                if desired_fields.contains_key(sf) {
                                    synced_shared.insert((locale.clone(), sf.to_string()));
                                }
                            }
                        }
                        let status = if dry_run { "DRY-RUN CREATE" } else { "CREATED" };
                        let _ = writeln!(out, "    -> {status} {locale}");
                    }
                }
                continue;
            }

            let loc_id = &live_locs[locale];
            let live_payload = helm_json(
                runner,
                &[
                    "localization".to_string(),
                    loc_id.clone(),
                    "show".to_string(),
                ],
            )?;
            let live_values_map = live_payload
                .get("values")
                .and_then(|v| v.as_object())
                .cloned();
            if locale == "en-US" {
                primary_loc_values = live_values_map.clone();
            }
            let mut changes = compute_field_changes(desired, live_values_map.as_ref());

            if action == MetadataAction::Sync {
                changes.retain(|(k, _, _)| {
                    !(SHARED_APP_INFO_FIELDS.contains(&k.as_str())
                        && synced_shared.contains(&(locale.clone(), k.clone())))
                });
            }

            if changes.is_empty() {
                let _ = writeln!(out, "  IN SYNC {locale}");
                continue;
            }

            has_drift = true;
            let field_names: Vec<&str> = changes.iter().map(|(k, _, _)| k.as_str()).collect();
            let _ = writeln!(
                out,
                "  UPDATE {locale} ({} field(s): {})",
                changes.len(),
                field_names.join(", ")
            );
            for (field_name, old_val, new_val) in &changes {
                for line in format_diff(field_name, old_val, new_val) {
                    let _ = writeln!(out, "{line}");
                }
            }

            if action == MetadataAction::Sync {
                let mut cmd = vec![
                    "localization".to_string(),
                    loc_id.clone(),
                    "update".to_string(),
                ];
                for field_name in ORDERED_FIELDS {
                    if let Some((_, _, new_val)) = changes.iter().find(|(k, _, _)| k == field_name)
                    {
                        if let Some(flag) = field_flag(field_name) {
                            cmd.push(flag.to_string());
                            cmd.push(new_val.clone());
                        }
                    }
                }
                if dry_run {
                    cmd.push("--dry-run".to_string());
                }
                if dry_run && !is_editable {
                    let _ = writeln!(
                        out,
                        "    -> DRY-RUN PLAN (needs editable draft): UPDATE {locale} ({})",
                        field_names.join(", ")
                    );
                } else {
                    helm_json(runner, &cmd)?;
                    if !dry_run {
                        for (field_name, _, _) in &changes {
                            if SHARED_APP_INFO_FIELDS.contains(&field_name.as_str()) {
                                synced_shared.insert((locale.clone(), field_name.clone()));
                            }
                        }
                    }
                    let status = if dry_run { "DRY-RUN UPDATE" } else { "UPDATED" };
                    let _ = writeln!(out, "    -> {status} {locale}");
                }
            }
        }

        if let Some(desired_notes) = docs.review_notes.get(platform) {
            let desired_norm = normalize_value(Some(desired_notes));
            let live_info = helm_json(
                runner,
                &[
                    "version".to_string(),
                    ver_id.to_string(),
                    "review-info".to_string(),
                ],
            )?;
            let live_notes = live_info
                .get("reviewDetail")
                .and_then(|d| d.get("notes"))
                .and_then(|n| n.as_str());
            let live_norm = normalize_value(live_notes);

            if live_norm == desired_norm {
                let _ = writeln!(
                    out,
                    "  OK review-info notes (in sync, {} chars)",
                    desired_norm.chars().count()
                );
            } else {
                has_drift = true;
                let _ = writeln!(out, "  UPDATE review-info notes:");
                for line in format_diff("reviewNotes", &live_norm, &desired_norm) {
                    let _ = writeln!(out, "{line}");
                }
                if action == MetadataAction::Sync {
                    if dry_run {
                        let _ = writeln!(
                            out,
                            "    DRY-RUN: helm-asc version {ver_id} review-info update --notes <{} chars>",
                            desired_norm.chars().count()
                        );
                    } else if is_editable {
                        helm_json(
                            runner,
                            &[
                                "version".to_string(),
                                ver_id.to_string(),
                                "review-info".to_string(),
                                "update".to_string(),
                                "--notes".to_string(),
                                desired_notes.clone(),
                            ],
                        )?;
                        let _ = writeln!(out, "    SYNCED review-info notes");
                    }
                }
            }
        }

        if action == MetadataAction::Diff && check_assets {
            let (a_err, a_warn) = audit_asc_assets_and_readiness(
                runner,
                ver_id,
                ver_str,
                asc_platform,
                primary_loc_values.as_ref(),
                out,
            );
            total_asset_errors += a_err;
            total_asset_warnings += a_warn;
        }
    }

    if !has_drift && total_asset_errors == 0 && total_asset_warnings == 0 {
        let _ = writeln!(
            out,
            "\nAll checked locales, platforms, and visual assets are in sync and launch-ready."
        );
    } else if !has_drift {
        let _ = writeln!(
            out,
            "\nText metadata is in sync; ASC asset/readiness audit reported {total_asset_errors} error(s), {total_asset_warnings} warning(s)."
        );
    }

    if check && (has_drift || total_asset_errors > 0) {
        let _ = writeln!(
            out,
            "\nMetadata drift or missing required ASC assets detected."
        );
        return Ok(1);
    }
    if strict && (has_drift || total_asset_errors > 0 || total_asset_warnings > 0) {
        let _ = writeln!(
            out,
            "\nStrict check failed: resolve metadata drift and ASC readiness warnings."
        );
        return Ok(1);
    }
    Ok(0)
}

pub fn dump_docs_json(docs: &ParsedStoreDocs, platforms: &[String], locales: &[String]) -> Value {
    let mut entries_map = Map::new();
    for p in platforms {
        for loc in locales {
            if let Some(entry) = docs.entries.get(&(p.clone(), loc.clone())) {
                let mut field_obj = Map::new();
                for (k, v) in entry.as_field_map() {
                    field_obj.insert(k.to_string(), Value::String(v));
                }
                entries_map.insert(format!("{p}:{loc}"), Value::Object(field_obj));
            }
        }
    }

    let mut wn_map = Map::new();
    for (k, v) in &docs.whats_new_versions {
        wn_map.insert(k.clone(), Value::String(v.clone()));
    }

    let mut rn_map = Map::new();
    for (k, v) in &docs.review_notes {
        rn_map.insert(k.clone(), Value::String(v.clone()));
    }

    serde_json::json!({
        "platforms": platforms,
        "locales": locales,
        "whatsNewVersions": wn_map,
        "reviewNotes": rn_map,
        "entries": entries_map,
    })
}
