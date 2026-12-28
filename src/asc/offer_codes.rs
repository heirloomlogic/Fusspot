use std::io::Write;
use std::path::PathBuf;

use regex::Regex;
use serde_json::{json, Value};

use crate::metadata::parser::MetadataError;
use crate::metadata::sync::{helm_json, HelmRunner};

#[derive(Debug, Clone)]
pub struct OfferCodesListOptions {
    pub app_id: Option<String>,
    pub iap_id: Option<String>,
    pub json: bool,
}

#[derive(Debug, Clone)]
pub struct OfferCodesGenerateOptions {
    pub iap_id: String,
    pub offer_code_id: String,
    pub count: u32,
    pub expiration_date: String,
    pub environment: String,
    pub export_csv: Option<PathBuf>,
    pub include_redeem_links: bool,
    pub dry_run: bool,
    pub yes: bool,
    pub json: bool,
}

#[derive(Debug, Clone)]
pub struct OfferCodesExportOptions {
    pub iap_id: String,
    pub offer_code_id: String,
    pub batch_id: String,
    pub path: PathBuf,
    pub include_redeem_links: bool,
    pub json: bool,
}

fn validate_date(date: &str) -> Result<(), MetadataError> {
    let re = Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("valid regex");
    if !re.is_match(date) {
        return Err(MetadataError::Validation(format!(
            "invalid --expiration-date '{date}' (expected YYYY-MM-DD)"
        )));
    }
    Ok(())
}

fn validate_env(env: &str) -> Result<String, MetadataError> {
    let low = env.trim().to_ascii_lowercase();
    match low.as_str() {
        "production" | "sandbox" => Ok(low),
        _ => Err(MetadataError::Validation(format!(
            "invalid --environment '{env}' (expected production or sandbox)"
        ))),
    }
}

fn extract_batch_id(val: &Value) -> Option<String> {
    val.get("batch")
        .and_then(|b| b.get("id"))
        .or_else(|| val.get("batchID"))
        .or_else(|| val.get("id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn list_offer_codes(
    opts: &OfferCodesListOptions,
    runner: &dyn HelmRunner,
    out: &mut dyn Write,
) -> Result<i32, MetadataError> {
    let iap_id = match opts.iap_id.as_deref().filter(|s| !s.is_empty()) {
        Some(id) => id.to_string(),
        None => {
            let Some(app_id) = opts.app_id.as_deref().filter(|s| !s.is_empty()) else {
                return Err(MetadataError::Validation(
                    "pass --iap-id <id> or --app-id <id> (or configure [app].asc_app_id)"
                        .to_string(),
                ));
            };
            let listed = helm_json(
                runner,
                &[
                    "apps".to_string(),
                    app_id.to_string(),
                    "inAppPurchases".to_string(),
                ],
            )?;
            let iaps = match listed.as_array() {
                Some(a) => a.as_slice(),
                None => listed
                    .get("inAppPurchases")
                    .and_then(|v| v.as_array())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            };
            if iaps.is_empty() {
                return Err(MetadataError::Validation(format!(
                    "no in-app purchases found for app {app_id}"
                )));
            }
            if iaps.len() > 1 {
                let choices: Vec<String> = iaps
                    .iter()
                    .map(|i| {
                        format!(
                            "{} ({})",
                            i.get("id").and_then(|v| v.as_str()).unwrap_or("?"),
                            i.get("name").and_then(|v| v.as_str()).unwrap_or("?")
                        )
                    })
                    .collect();
                return Err(MetadataError::Validation(format!(
                    "multiple IAPs found; pass --iap-id one of: {}",
                    choices.join(", ")
                )));
            }
            iaps[0]
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| MetadataError::Validation("IAP missing id".to_string()))?
                .to_string()
        }
    };

    let offers = helm_json(
        runner,
        &[
            "inAppPurchase".to_string(),
            iap_id.clone(),
            "offers".to_string(),
        ],
    )?;

    if opts.json {
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&offers).unwrap_or_default()
        );
    } else {
        let iap_name = offers.get("name").and_then(|v| v.as_str()).unwrap_or("?");
        let _ = writeln!(out, "IAP {iap_id} ({iap_name}) offer codes:");
        let codes = offers
            .get("offerCodes")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if codes.is_empty() {
            let _ = writeln!(out, "  (none)");
        } else {
            for c in codes {
                let id = c.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                let name = c.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                let active = c.get("isActive").and_then(|v| v.as_bool()).unwrap_or(false);
                let prod = c
                    .get("productionCodeCount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let sand = c
                    .get("sandboxCodeCount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let elig: Vec<&str> = c
                    .get("customerEligibilities")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|e| e.as_str()).collect())
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "  - {name} ({id}) active={active} prod={prod} sandbox={sand} elig=[{}]",
                    elig.join(",")
                );
            }
        }
    }

    Ok(0)
}

pub fn generate_offer_codes(
    opts: &OfferCodesGenerateOptions,
    runner: &dyn HelmRunner,
    out: &mut dyn Write,
) -> Result<i32, MetadataError> {
    if opts.count == 0 {
        return Err(MetadataError::Validation(
            "--count must be greater than 0".to_string(),
        ));
    }
    validate_date(&opts.expiration_date)?;
    let env = validate_env(&opts.environment)?;
    let is_live = opts.yes && !opts.dry_run;

    let base_args = vec![
        "inAppPurchase".to_string(),
        opts.iap_id.clone(),
        "offers".to_string(),
        "offer-code".to_string(),
        opts.offer_code_id.clone(),
        "create-one-time-code".to_string(),
        "--number-of-codes".to_string(),
        opts.count.to_string(),
        "--expiration-date".to_string(),
        opts.expiration_date.clone(),
        "--environment".to_string(),
        env.clone(),
    ];

    let mut dry_args = base_args.clone();
    dry_args.push("--dry-run".to_string());
    let dry_res = helm_json(runner, &dry_args)?;

    if !is_live {
        if opts.json {
            let payload = json!({
                "iapID": opts.iap_id,
                "offerCodeID": opts.offer_code_id,
                "count": opts.count,
                "expirationDate": opts.expiration_date,
                "environment": env,
                "exportCsv": opts.export_csv.as_ref().map(|p| p.display().to_string()),
                "includeRedeemLinks": opts.include_redeem_links,
                "dryRun": true,
                "generated": false,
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
                "DRY-RUN would generate {} {env} one-time code(s) on offer-code {} (IAP {}), expiring {}.",
                opts.count, opts.offer_code_id, opts.iap_id, opts.expiration_date
            );
            if let Some(ref csv_path) = opts.export_csv {
                let _ = writeln!(
                    out,
                    "  -> then export CSV to {} (include_redeem_links={})",
                    csv_path.display(),
                    opts.include_redeem_links
                );
            }
            let _ = writeln!(
                out,
                "\nRe-run with --yes (and without --dry-run) to generate."
            );
        }
        return Ok(0);
    }

    let mut live_args = base_args;
    live_args.push("--yes".to_string());
    let live_res = helm_json(runner, &live_args)?;
    let batch_id = extract_batch_id(&live_res);

    let mut exported_path: Option<String> = None;
    if let Some(ref csv_path) = opts.export_csv {
        let Some(ref bid) = batch_id else {
            return Err(MetadataError::Validation(format!(
                "generated codes but could not determine batch ID from response for CSV export: {live_res}"
            )));
        };
        let mut export_args = vec![
            "inAppPurchase".to_string(),
            opts.iap_id.clone(),
            "offers".to_string(),
            "offer-code".to_string(),
            opts.offer_code_id.clone(),
            "export-one-time-codes".to_string(),
            "--batch-id".to_string(),
            bid.clone(),
            "--path".to_string(),
            csv_path.display().to_string(),
        ];
        if opts.include_redeem_links {
            export_args.push("--include-redeem-links".to_string());
        }
        helm_json(runner, &export_args)?;
        exported_path = Some(csv_path.display().to_string());
    }

    if opts.json {
        let payload = json!({
            "iapID": opts.iap_id,
            "offerCodeID": opts.offer_code_id,
            "count": opts.count,
            "expirationDate": opts.expiration_date,
            "environment": env,
            "batchID": batch_id,
            "exportedCsv": exported_path,
            "dryRun": false,
            "generated": true,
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
            "GENERATED {} {env} one-time code(s) batch={}",
            opts.count,
            batch_id.as_deref().unwrap_or("?")
        );
        if let Some(ref p) = exported_path {
            let _ = writeln!(out, "EXPORTED CSV to {p}");
        }
    }

    Ok(0)
}

pub fn export_offer_codes(
    opts: &OfferCodesExportOptions,
    runner: &dyn HelmRunner,
    out: &mut dyn Write,
) -> Result<i32, MetadataError> {
    let mut args = vec![
        "inAppPurchase".to_string(),
        opts.iap_id.clone(),
        "offers".to_string(),
        "offer-code".to_string(),
        opts.offer_code_id.clone(),
        "export-one-time-codes".to_string(),
        "--batch-id".to_string(),
        opts.batch_id.clone(),
        "--path".to_string(),
        opts.path.display().to_string(),
    ];
    if opts.include_redeem_links {
        args.push("--include-redeem-links".to_string());
    }
    let res = helm_json(runner, &args)?;
    if opts.json {
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&res).unwrap_or_default()
        );
    } else {
        let _ = writeln!(
            out,
            "EXPORTED batch {} to {}",
            opts.batch_id,
            opts.path.display()
        );
    }
    Ok(0)
}
