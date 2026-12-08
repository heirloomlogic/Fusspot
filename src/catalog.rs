use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::Value;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CatalogError {
    #[error("file not found: {0}")]
    NotFound(PathBuf),
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not parse knownRegions from {0}")]
    MissingKnownRegions(PathBuf),
    #[error("invalid string catalog JSON in {path}: {detail}")]
    InvalidJson { path: PathBuf, detail: String },
    #[error("string catalog check failed")]
    ValidationFailed(CatalogReport),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogReport {
    pub key_count: usize,
    pub region_count: usize,
    pub regions: Vec<String>,
    pub extracted: Vec<String>,
    pub unfinished: Vec<String>,
    pub untranslated: Vec<String>,
}

impl CatalogReport {
    pub fn has_failures(&self) -> bool {
        !self.extracted.is_empty() || !self.unfinished.is_empty() || !self.untranslated.is_empty()
    }

    pub fn format_failures(&self) -> String {
        let mut out = String::new();
        let mut append_cat = |title: &str, detail: &str, offenders: &[String]| {
            if offenders.is_empty() {
                return;
            }
            out.push_str(&format!("error: {title} ({})\n", offenders.len()));
            out.push_str(&format!("  {detail}\n"));
            for offender in offenders {
                out.push_str(&format!("    {offender}\n"));
            }
        };

        append_cat(
            "keys carrying an extractionState",
            "dropped from every compiled .lproj — clear the field and set the English unit to \"translated\"",
            &self.extracted,
        );
        append_cat(
            "units that are not translated",
            "a unit in \"new\" or \"needs_review\" is an unfinished translation",
            &self.unfinished,
        );
        append_cat(
            "keys missing a language the project ships",
            &format!("knownRegions declares: {}", self.regions.join(" ")),
            &self.untranslated,
        );
        out
    }
}

pub fn parse_known_regions(pbxproj_text: &str) -> Option<BTreeSet<String>> {
    let re = Regex::new(r"knownRegions\s*=\s*\(([^)]*)\)").ok()?;
    let caps = re.captures(pbxproj_text)?;
    let mut regions = BTreeSet::new();
    for raw in caps[1].split(',') {
        let cleaned = raw
            .trim()
            .trim_matches(|c| c == '"' || c == ',' || c == '\'')
            .trim();
        if !cleaned.is_empty() && cleaned != "Base" {
            regions.insert(cleaned.to_string());
        }
    }
    Some(regions)
}

pub fn check_catalog(
    catalog_path: &Path,
    project_pbxproj_path: &Path,
) -> Result<CatalogReport, CatalogError> {
    if !catalog_path.is_file() {
        return Err(CatalogError::NotFound(catalog_path.to_path_buf()));
    }
    if !project_pbxproj_path.is_file() {
        return Err(CatalogError::NotFound(project_pbxproj_path.to_path_buf()));
    }

    let pbx_text = fs::read_to_string(project_pbxproj_path).map_err(|source| CatalogError::Io {
        path: project_pbxproj_path.to_path_buf(),
        source,
    })?;
    let regions = parse_known_regions(&pbx_text)
        .ok_or_else(|| CatalogError::MissingKnownRegions(project_pbxproj_path.to_path_buf()))?;

    let catalog_text = fs::read_to_string(catalog_path).map_err(|source| CatalogError::Io {
        path: catalog_path.to_path_buf(),
        source,
    })?;
    let root_val: Value =
        serde_json::from_str(&catalog_text).map_err(|e| CatalogError::InvalidJson {
            path: catalog_path.to_path_buf(),
            detail: e.to_string(),
        })?;
    let strings_obj = root_val
        .get("strings")
        .and_then(|v| v.as_object())
        .ok_or_else(|| CatalogError::InvalidJson {
            path: catalog_path.to_path_buf(),
            detail: "missing \"strings\" object".to_string(),
        })?;

    let sorted_strings: BTreeMap<&String, &Value> = strings_obj.iter().collect();
    let mut extracted = Vec::new();
    let mut unfinished = Vec::new();
    let mut untranslated = Vec::new();

    for (key, entry) in &sorted_strings {
        if let Some(ext_state) = entry.get("extractionState").and_then(|v| v.as_str()) {
            if !ext_state.is_empty() {
                extracted.push(format!("{key} (extractionState: {ext_state})"));
            }
        }

        let mut present_langs = BTreeSet::new();
        if let Some(locs) = entry.get("localizations").and_then(|v| v.as_object()) {
            let sorted_locs: BTreeMap<&String, &Value> = locs.iter().collect();
            for (lang, loc_entry) in sorted_locs {
                present_langs.insert((*lang).clone());
                let state = loc_entry
                    .pointer("/stringUnit/state")
                    .and_then(|v| v.as_str());
                if state != Some("translated") {
                    unfinished.push(format!("{key} [{lang}: {}]", state.unwrap_or("None")));
                }
            }
        }

        let missing: Vec<String> = regions.difference(&present_langs).cloned().collect();
        if !missing.is_empty() {
            untranslated.push(format!("{key} [{}]", missing.join(" ")));
        }
    }

    let report = CatalogReport {
        key_count: sorted_strings.len(),
        region_count: regions.len(),
        regions: regions.into_iter().collect(),
        extracted,
        unfinished,
        untranslated,
    };

    if report.has_failures() {
        return Err(CatalogError::ValidationFailed(report));
    }
    Ok(report)
}
