use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use regex::Regex;
use thiserror::Error;

pub const SHARED_APP_INFO_FIELDS: [&str; 2] = ["name", "subtitle"];
pub const ORDERED_FIELDS: [&str; 6] = [
    "name",
    "subtitle",
    "keywords",
    "promotionalText",
    "description",
    "whatsNew",
];

#[derive(Debug, Error)]
pub enum MetadataError {
    #[error("{0}")]
    Validation(String),
}

pub fn field_limit(field: &str) -> Option<usize> {
    match field {
        "name" | "subtitle" => Some(30),
        "keywords" => Some(100),
        "promotionalText" => Some(170),
        "description" | "whatsNew" => Some(4000),
        _ => None,
    }
}

pub fn field_flag(field: &str) -> Option<&'static str> {
    match field {
        "name" => Some("--name"),
        "subtitle" => Some("--subtitle"),
        "keywords" => Some("--keywords"),
        "promotionalText" => Some("--promotional-text"),
        "description" => Some("--description"),
        "whatsNew" => Some("--whats-new"),
        _ => None,
    }
}

pub fn platform_to_asc(platform: &str) -> &'static str {
    match platform {
        "mac" => "macOS",
        "ios" => "iOS",
        "tv" => "tvOS",
        _ => "iOS",
    }
}

pub fn platform_label(platform: &str) -> &'static str {
    match platform {
        "mac" => "macOS",
        "ios" => "iOS/iPadOS",
        "tv" => "tvOS",
        _ => "iOS/iPadOS",
    }
}

pub fn normalize_platform_alias(raw: &str) -> Option<&'static str> {
    match raw.to_ascii_lowercase().as_str() {
        "mac" | "macos" | "osx" => Some("mac"),
        "ios" | "ipados" | "iphone" | "ipad" => Some("ios"),
        "tv" | "tvos" | "appletv" => Some("tv"),
        _ => None,
    }
}

pub fn split_list_tokens(raw: Option<&str>) -> Vec<String> {
    let Some(s) = raw else {
        return Vec::new();
    };
    s.split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn normalize_platforms(
    platform_args: &[String],
    platforms_str: Option<&str>,
) -> Result<Option<Vec<String>>, MetadataError> {
    let mut tokens = platform_args.to_vec();
    tokens.extend(split_list_tokens(platforms_str));
    if tokens.is_empty() {
        return Ok(None);
    }
    let mut normalized = Vec::new();
    for raw in tokens {
        let mapped = normalize_platform_alias(&raw).ok_or_else(|| {
            MetadataError::Validation(format!(
                "Unsupported platform '{raw}' (expected: mac, ios, tv)"
            ))
        })?;
        if !normalized.iter().any(|p| p == mapped) {
            normalized.push(mapped.to_string());
        }
    }
    Ok(Some(normalized))
}

pub fn normalize_locales(locale_args: &[String], locales_str: Option<&str>) -> Option<Vec<String>> {
    let mut tokens = locale_args.to_vec();
    tokens.extend(split_list_tokens(locales_str));
    if tokens.is_empty() {
        return None;
    }
    let mut deduped = Vec::new();
    for tok in tokens {
        if !deduped.contains(&tok) {
            deduped.push(tok);
        }
    }
    Some(deduped)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocaleMetadata {
    pub locale: String,
    pub platform: String,
    pub name: String,
    pub subtitle: String,
    pub keywords: String,
    pub description: String,
    pub promotional_text: Option<String>,
    pub whats_new: Option<String>,
}

impl LocaleMetadata {
    pub fn as_field_map(&self) -> BTreeMap<&'static str, String> {
        let mut fields = BTreeMap::new();
        fields.insert("name", self.name.clone());
        fields.insert("subtitle", self.subtitle.clone());
        fields.insert("keywords", self.keywords.clone());
        fields.insert("description", self.description.clone());
        if let Some(promo) = &self.promotional_text {
            fields.insert("promotionalText", promo.clone());
        }
        if let Some(wn) = &self.whats_new {
            fields.insert("whatsNew", wn.clone());
        }
        fields
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedStoreDocs {
    pub platforms: Vec<String>,
    pub locales: Vec<String>,
    pub entries: BTreeMap<(String, String), LocaleMetadata>,
    pub whats_new_versions: BTreeMap<String, String>,
    pub review_notes: BTreeMap<String, String>,
}

pub fn normalize_heading_key(heading: &str) -> String {
    let re = Regex::new(r"^\d+\.\s*").expect("valid regex");
    re.replace(heading.trim(), "").to_lowercase()
}

pub fn split_headings(markdown: &str, level: usize) -> Vec<(String, String)> {
    let prefix = "#".repeat(level) + " ";
    let heading_re =
        Regex::new(&format!(r"^{}(.+?)\s*$", regex::escape(&prefix))).expect("valid regex");
    let higher_re = Regex::new(&format!(r"^#{{1,{level}}}\s+")).expect("valid regex");

    let mut result = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut buf: Vec<&str> = Vec::new();
    let mut in_fence = false;

    for line in markdown.lines() {
        let stripped = line.trim();
        if stripped.starts_with("```") {
            in_fence = !in_fence;
            if current_heading.is_some() {
                buf.push(line);
            }
            continue;
        }
        if !in_fence {
            if let Some(caps) = heading_re.captures(line) {
                if let Some(prev) = current_heading.take() {
                    result.push((prev, buf.join("\n")));
                    buf.clear();
                }
                current_heading = Some(caps[1].trim().to_string());
                continue;
            }
            if current_heading.is_some() && higher_re.is_match(line) {
                if let Some(prev) = current_heading.take() {
                    result.push((prev, buf.join("\n")));
                    buf.clear();
                }
                continue;
            }
        }
        if current_heading.is_some() {
            buf.push(line);
        }
    }

    if let Some(prev) = current_heading {
        result.push((prev, buf.join("\n")));
    }
    result
}

/// Ordered key-value pairs preserving insertion order (matching Python dict behavior).
pub type OrderedBlocks = Vec<(String, String)>;

fn insert_ordered(blocks: &mut OrderedBlocks, key: String, val: String) {
    if let Some((_, existing)) = blocks.iter_mut().find(|(k, _)| k == &key) {
        *existing = val;
    } else {
        blocks.push((key, val));
    }
}

pub fn extract_labeled_blocks(section_body: &str) -> OrderedBlocks {
    let mut blocks: OrderedBlocks = Vec::new();
    let lines: Vec<&str> = section_body.lines().collect();
    let mut label = "default".to_string();
    let mut i = 0;

    while i < lines.len() {
        let stripped = lines[i].trim();
        if stripped.starts_with("```") {
            let mut buf = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                buf.push(lines[i]);
                i += 1;
            }
            let text = buf.join("\n").trim().to_string();
            if !text.is_empty() {
                let mut key = label.clone();
                if blocks.iter().any(|(k, _)| k == &key) {
                    let mut suffix = 2usize;
                    while blocks.iter().any(|(k, _)| k == &format!("{key}#{suffix}")) {
                        suffix += 1;
                    }
                    key = format!("{key}#{suffix}");
                }
                blocks.push((key, text));
            }
            label = "default".to_string();
        } else if stripped.ends_with(':')
            && stripped.chars().count() <= 60
            && !stripped.starts_with('#')
        {
            label = stripped[..stripped.len() - 1].trim().to_string();
        }
        i += 1;
    }
    blocks
}

pub fn extract_metadata_table(markdown: &str) -> OrderedBlocks {
    let mut values = Vec::new();
    let sep_re = Regex::new(r"^[-:\s]+$").expect("valid regex");
    for line in markdown.lines() {
        let stripped = line.trim();
        if !(stripped.starts_with('|') && stripped.ends_with('|')) {
            continue;
        }
        let inner = stripped.trim_matches('|');
        let cells: Vec<&str> = inner.split('|').map(str::trim).collect();
        if cells.len() < 2 {
            continue;
        }
        let key = cells[0];
        let val = cells[1];
        if key.is_empty() || sep_re.is_match(key) || key.eq_ignore_ascii_case("field") {
            continue;
        }
        if !val.is_empty() && val != "—" {
            insert_ordered(&mut values, key.to_lowercase(), val.to_string());
        }
    }
    values
}

fn extract_shared_field(
    blocks: &OrderedBlocks,
    field_name: &str,
    locale: &str,
) -> Result<String, MetadataError> {
    let mut non_watch: Vec<(&str, &str)> = blocks
        .iter()
        .filter(|(k, _)| !k.to_ascii_lowercase().contains("watch"))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    if non_watch.is_empty() {
        return Err(MetadataError::Validation(format!(
            "{locale}: missing {field_name} block in STORE-LISTING.md"
        )));
    }
    let mut unique_values: Vec<&str> = Vec::new();
    for (_, val) in &non_watch {
        if !unique_values.contains(val) {
            unique_values.push(val);
        }
    }
    if unique_values.len() > 1 {
        non_watch.sort_by_key(|(a, _)| *a);
        let summary: Vec<String> = non_watch
            .iter()
            .map(|(k, v)| format!("{k}={v:?}"))
            .collect();
        return Err(MetadataError::Validation(format!(
            "{locale}: conflicting {field_name} values across platforms ({}); universal App Store Connect records share one appInfoLocalization Name and Subtitle per locale.",
            summary.join(", ")
        )));
    }
    Ok(unique_values[0].to_string())
}

fn extract_platform_block(
    blocks: &OrderedBlocks,
    platform: &str,
    field_name: &str,
    locale: &str,
) -> Result<String, MetadataError> {
    let target = platform_label(platform).to_ascii_lowercase();
    for (key, val) in blocks {
        if key.to_ascii_lowercase() == target {
            return Ok(val.clone());
        }
    }
    for (key, val) in blocks {
        let low = key.to_ascii_lowercase();
        if platform == "mac" && (low.contains("macos") || low == "mac") {
            return Ok(val.clone());
        }
        if platform == "ios"
            && (low.contains("ios") || low.contains("iphone") || low.contains("ipad"))
        {
            return Ok(val.clone());
        }
        if platform == "tv" && (low.contains("tvos") || low == "tv" || low.contains("apple tv")) {
            return Ok(val.clone());
        }
    }
    if blocks.len() == 1 && blocks[0].0 == "default" {
        return Ok(blocks[0].1.clone());
    }
    Err(MetadataError::Validation(format!(
        "{locale}: missing {} block for {field_name}",
        platform_label(platform)
    )))
}

fn extract_marked_or_prose_description(
    section_body: &str,
    platform: &str,
    locale: &str,
) -> Result<String, MetadataError> {
    let blocks = extract_labeled_blocks(section_body);
    if !blocks.is_empty() {
        return if blocks.len() > 1 {
            extract_platform_block(&blocks, platform, "Description", locale)
        } else {
            Ok(blocks[0].1.clone())
        };
    }
    let marker_re = Regex::new(
        r"(?si)<!--\s*app-store-description:start\s*-->(.*?)<!--\s*app-store-description:end\s*-->",
    )
    .expect("valid regex");
    if let Some(caps) = marker_re.captures(section_body) {
        return Ok(caps[1].trim().to_string());
    }
    let comment_re = Regex::new(r"(?s)<!--.*?-->").expect("valid regex");
    Ok(comment_re.replace_all(section_body, "").trim().to_string())
}

fn validate_entry(entry: &LocaleMetadata) -> Result<(), MetadataError> {
    let comma_space_after = Regex::new(r",\s+").expect("valid regex");
    let comma_space_before = Regex::new(r"\s+,").expect("valid regex");

    for (field_name, value) in entry.as_field_map() {
        let limit = field_limit(field_name).expect("known field limit");
        if value.trim().is_empty() {
            return Err(MetadataError::Validation(format!(
                "{} [{}]: {field_name} is empty",
                entry.locale, entry.platform
            )));
        }
        let char_len = value.chars().count();
        if char_len > limit {
            return Err(MetadataError::Validation(format!(
                "{} [{}]: {field_name} exceeds {limit} chars ({char_len}/{limit})",
                entry.locale, entry.platform
            )));
        }
    }

    if comma_space_after.is_match(&entry.keywords) || comma_space_before.is_match(&entry.keywords) {
        return Err(MetadataError::Validation(format!(
            "{} [{}]: keywords contain spaces around commas ({:?})",
            entry.locale, entry.platform, entry.keywords
        )));
    }
    if entry.keywords.split(',').any(str::is_empty) {
        return Err(MetadataError::Validation(format!(
            "{} [{}]: keywords contain an empty comma-separated entry ({:?})",
            entry.locale, entry.platform, entry.keywords
        )));
    }
    Ok(())
}

pub fn lookup_ordered<'a>(map: &'a [(String, String)], keys: &[&str]) -> &'a str {
    for target in keys {
        if let Some((_, val)) = map.iter().find(|(k, _)| k == target) {
            return val.as_str();
        }
    }
    ""
}

fn has_any_key(map: &[(String, String)], keys: &[&str]) -> bool {
    keys.iter()
        .any(|target| map.iter().any(|(k, _)| k == target))
}

fn detect_platforms(
    top_map: &[(String, String)],
    kw_blocks: &OrderedBlocks,
    promo_blocks: &OrderedBlocks,
    table_meta: &OrderedBlocks,
) -> Vec<String> {
    let mut detected = Vec::new();
    if has_any_key(top_map, &["macos description", "mac description"]) {
        detected.push("mac".to_string());
    }
    if has_any_key(
        top_map,
        &[
            "ios/ipados description",
            "ios description",
            "iphone/ipad description",
        ],
    ) {
        detected.push("ios".to_string());
    }
    if has_any_key(
        top_map,
        &["tvos description", "tv description", "apple tv description"],
    ) {
        detected.push("tv".to_string());
    }
    if !detected.is_empty() {
        return detected;
    }

    let labels: Vec<String> = kw_blocks
        .iter()
        .chain(promo_blocks.iter())
        .map(|(k, _)| k.as_str())
        .filter(|k| *k != "default")
        .map(str::to_ascii_lowercase)
        .collect();
    if labels.iter().any(|l| l.contains("mac")) {
        detected.push("mac".to_string());
    }
    if labels
        .iter()
        .any(|l| l.contains("ios") || l.contains("iphone") || l.contains("ipad"))
    {
        detected.push("ios".to_string());
    }
    if labels.iter().any(|l| l.contains("tv")) {
        detected.push("tv".to_string());
    }
    if !detected.is_empty() {
        return detected;
    }

    let plat_text = lookup_ordered(table_meta, &["platforms"]).to_ascii_lowercase();
    if !plat_text.is_empty() {
        if plat_text.contains("macos") || plat_text.contains("mac ") {
            detected.push("mac".to_string());
        }
        if plat_text.contains("ios") || plat_text.contains("ipados") || plat_text.contains("iphone")
        {
            detected.push("ios".to_string());
        }
        if plat_text.contains("tvos") || plat_text.contains("apple tv") {
            detected.push("tv".to_string());
        }
        if !detected.is_empty() {
            return detected;
        }
    }

    vec!["ios".to_string()]
}

fn resolve_description(
    section_map: &[(String, String)],
    platform: &str,
    locale_prefix: &str,
) -> Result<String, MetadataError> {
    let prefix = if locale_prefix.is_empty() {
        String::new()
    } else {
        format!("{locale_prefix} ")
    };
    let platform_keys: &[&str] = match platform {
        "mac" => &["macos description", "mac description"],
        "tv" => &["tvos description", "tv description", "apple tv description"],
        _ => &[
            "ios/ipados description",
            "ios description",
            "iphone/ipad description",
        ],
    };
    let generic_keys: &[&str] = &["app store description", "description", "app description"];

    let mut candidates = Vec::new();
    for k in platform_keys.iter().chain(generic_keys.iter()) {
        candidates.push(format!("{prefix}{k}"));
    }
    if !locale_prefix.is_empty() {
        for k in platform_keys.iter().chain(generic_keys.iter()) {
            candidates.push((*k).to_string());
        }
    }

    let locale = if locale_prefix.is_empty() {
        "en-US"
    } else {
        locale_prefix
    };
    for key in candidates {
        if let Some((_, body)) = section_map.iter().find(|(k, _)| k == &key) {
            if !body.is_empty() {
                let text = extract_marked_or_prose_description(body, platform, locale)?;
                if !text.is_empty() {
                    return Ok(text);
                }
            }
        }
    }
    Ok(String::new())
}

fn extract_first_fenced_block(body: &str) -> Option<String> {
    let lines: Vec<&str> = body.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim().starts_with("```") {
            let mut buf = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                buf.push(lines[i]);
                i += 1;
            }
            let text = buf.join("\n").trim().to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
        i += 1;
    }
    None
}

pub fn parse_review_notes(submission_md: &str, platforms: &[String]) -> BTreeMap<String, String> {
    let sections = split_headings(submission_md, 2);
    let review_body = sections
        .into_iter()
        .find(|(h, _)| {
            let low = h.to_ascii_lowercase();
            low.contains("app review notes") || low.contains("reviewer notes")
        })
        .map(|(_, b)| b)
        .unwrap_or_default();

    if review_body.is_empty() {
        return BTreeMap::new();
    }

    let platform_set: HashSet<&str> = platforms.iter().map(String::as_str).collect();
    let mut notes = BTreeMap::new();

    for (heading, body) in split_headings(&review_body, 3) {
        let low = heading.to_ascii_lowercase();
        let platform = if low.contains("watch") {
            continue;
        } else if low.contains("macos") || low.starts_with("mac ") || low == "mac" {
            "mac"
        } else if low.contains("ios") || low.contains("ipados") || low.contains("iphone") {
            "ios"
        } else if low.contains("tvos") || low.starts_with("tv ") || low == "tv" {
            "tv"
        } else {
            continue;
        };

        if !platform_set.contains(platform) || notes.contains_key(platform) {
            continue;
        }
        if let Some(block) = extract_first_fenced_block(&body) {
            notes.insert(platform.to_string(), block);
        }
    }

    notes
}

pub fn parse_whats_new(
    submission_md: &str,
    target_version: Option<&str>,
    platforms: &[String],
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let sections = split_headings(submission_md, 2);
    let whats_new_body = sections
        .into_iter()
        .find(|(h, _)| {
            let low = h.to_ascii_lowercase();
            low.contains("what's new") || low.contains("release notes")
        })
        .map(|(_, b)| b)
        .unwrap_or_default();

    if whats_new_body.is_empty() {
        return (BTreeMap::new(), BTreeMap::new());
    }

    let sub_sections = split_headings(&whats_new_body, 3);
    let mut notes = BTreeMap::new();
    let mut matched_versions = BTreeMap::new();
    let platform_set: HashSet<&str> = platforms.iter().map(String::as_str).collect();

    let pick_candidate = |candidates: Vec<(String, String)>| -> Option<(String, String)> {
        if candidates.is_empty() {
            return None;
        }
        if let Some(ver) = target_version {
            if let Some(found) = candidates.iter().find(|(v, _)| v == ver) {
                return Some(found.clone());
            }
        }
        candidates.into_iter().next()
    };

    for (platform, prefix) in [("mac", "macOS"), ("ios", "iOS"), ("tv", "tvOS")] {
        if !platform_set.contains(platform) {
            continue;
        }
        let re = Regex::new(&format!(
            r"(?i)^{}\s+([0-9][0-9A-Za-z._-]*)$",
            regex::escape(prefix)
        ))
        .expect("valid regex");
        let mut candidates = Vec::new();
        for (heading, body) in &sub_sections {
            if let Some(caps) = re.captures(heading) {
                let blocks = extract_labeled_blocks(body);
                if let Some((_, first)) = blocks.into_iter().next() {
                    candidates.push((caps[1].to_string(), first));
                }
            }
        }
        if let Some((ver, text)) = pick_candidate(candidates) {
            matched_versions.insert(platform.to_string(), ver);
            notes.insert(platform.to_string(), text);
        }
    }

    let generic_re =
        Regex::new(r"(?i)^(?:version\s+)?v?([0-9][0-9A-Za-z._-]*)$").expect("valid regex");
    let mut generic_candidates = Vec::new();
    for (heading, body) in &sub_sections {
        if let Some(caps) = generic_re.captures(heading.trim()) {
            let blocks = extract_labeled_blocks(body);
            if let Some((_, first)) = blocks.into_iter().next() {
                generic_candidates.push((caps[1].to_string(), first));
            }
        }
    }
    if let Some((ver, text)) = pick_candidate(generic_candidates) {
        for platform in platforms {
            if !notes.contains_key(platform) {
                matched_versions.insert(platform.clone(), ver.clone());
                notes.insert(platform.clone(), text.clone());
            }
        }
    }

    (notes, matched_versions)
}

pub fn parse_store_docs(
    store_listing_path: &Path,
    submission_path: Option<&Path>,
    target_version: Option<&str>,
    platforms: Option<&[String]>,
) -> Result<ParsedStoreDocs, MetadataError> {
    if !store_listing_path.is_file() {
        return Err(MetadataError::Validation(format!(
            "Store listing file not found: {}",
            store_listing_path.display()
        )));
    }
    let store_md = fs::read_to_string(store_listing_path).map_err(|e| {
        MetadataError::Validation(format!(
            "failed to read {}: {e}",
            store_listing_path.display()
        ))
    })?;

    let top_sections = split_headings(&store_md, 2);
    let mut top_map: Vec<(String, String)> = Vec::new();
    for (h, b) in &top_sections {
        insert_ordered(&mut top_map, normalize_heading_key(h), b.clone());
    }

    let en_name_body = lookup_ordered(&top_map, &["name", "app name", "title", "app title"]);
    let en_sub_body = lookup_ordered(&top_map, &["subtitle", "subtitles"]);
    let en_kw_body = lookup_ordered(&top_map, &["keywords", "keyword"]);
    let en_promo_body = lookup_ordered(&top_map, &["promotional text", "promo text"]);

    let table_meta_body = lookup_ordered(
        &top_map,
        &[
            "app store connect metadata",
            "metadata",
            "app store metadata",
        ],
    );
    let table_meta = if table_meta_body.is_empty() {
        Vec::new()
    } else {
        extract_metadata_table(table_meta_body)
    };

    let mut en_name_blocks = extract_labeled_blocks(en_name_body);
    if en_name_blocks.is_empty() {
        let val = lookup_ordered(&table_meta, &["app name", "name", "title", "app title"]);
        if !val.is_empty() {
            en_name_blocks.push(("default".to_string(), val.to_string()));
        }
    }

    let mut en_sub_blocks = extract_labeled_blocks(en_sub_body);
    if en_sub_blocks.is_empty() {
        let val = lookup_ordered(&table_meta, &["subtitle", "subtitles"]);
        if !val.is_empty() {
            en_sub_blocks.push(("default".to_string(), val.to_string()));
        }
    }

    let mut en_kw_blocks = extract_labeled_blocks(en_kw_body);
    if en_kw_blocks.is_empty() {
        let val = lookup_ordered(&table_meta, &["keywords", "keyword"]);
        if !val.is_empty() {
            en_kw_blocks.push(("default".to_string(), val.to_string()));
        }
    }

    let mut en_promo_blocks = extract_labeled_blocks(en_promo_body);
    if en_promo_blocks.is_empty() {
        let val = lookup_ordered(&table_meta, &["promotional text", "promo text"]);
        if !val.is_empty() {
            en_promo_blocks.push(("default".to_string(), val.to_string()));
        }
    }

    let resolved_platforms = match platforms {
        Some(p) => p.to_vec(),
        None => detect_platforms(&top_map, &en_kw_blocks, &en_promo_blocks, &table_meta),
    };

    let (whats_new_notes, whats_new_versions, review_notes) = match submission_path {
        Some(sub_path) if sub_path.is_file() => {
            let sub_md = fs::read_to_string(sub_path).map_err(|e| {
                MetadataError::Validation(format!("failed to read {}: {e}", sub_path.display()))
            })?;
            let (wn, wn_vers) = parse_whats_new(&sub_md, target_version, &resolved_platforms);
            let rn = parse_review_notes(&sub_md, &resolved_platforms);
            (wn, wn_vers, rn)
        }
        _ => (BTreeMap::new(), BTreeMap::new(), BTreeMap::new()),
    };

    let mut entries = BTreeMap::new();
    let mut locales = vec!["en-US".to_string()];

    let en_name = extract_shared_field(&en_name_blocks, "Name", "en-US")?;
    let en_subtitle = extract_shared_field(&en_sub_blocks, "Subtitle", "en-US")?;

    let listing_filename = store_listing_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("STORE-LISTING.md");

    for platform in &resolved_platforms {
        let desc_text = resolve_description(&top_map, platform, "")?;
        if desc_text.is_empty() {
            return Err(MetadataError::Validation(format!(
                "en-US: missing {} Description section in {listing_filename}",
                platform_label(platform)
            )));
        }
        let promo_text = if !en_promo_blocks.is_empty() {
            Some(extract_platform_block(
                &en_promo_blocks,
                platform,
                "Promotional text",
                "en-US",
            )?)
        } else {
            None
        };
        let keywords = extract_platform_block(&en_kw_blocks, platform, "Keywords", "en-US")?;
        let entry = LocaleMetadata {
            locale: "en-US".to_string(),
            platform: platform.clone(),
            name: en_name.clone(),
            subtitle: en_subtitle.clone(),
            keywords,
            description: desc_text,
            promotional_text: promo_text,
            whats_new: whats_new_notes.get(platform).cloned(),
        };
        validate_entry(&entry)?;
        entries.insert((platform.clone(), "en-US".to_string()), entry);
    }

    let locale_heading_re =
        Regex::new(r"\(([a-z]{2}(?:-[A-Za-z]{2,4})?)\)\s*$").expect("valid regex");
    for (heading, body) in &top_sections {
        let Some(caps) = locale_heading_re.captures(heading) else {
            continue;
        };
        let locale = caps[1].to_string();
        if locale == "en-US" {
            continue;
        }
        let mut sub_map: Vec<(String, String)> = Vec::new();
        for (h, b) in split_headings(body, 3) {
            insert_ordered(&mut sub_map, normalize_heading_key(&h), b);
        }
        let loc_low = locale.to_ascii_lowercase();

        let loc_name_keys = [
            format!("{loc_low} name"),
            format!("{loc_low} title"),
            "name".to_string(),
            "title".to_string(),
        ];
        let loc_sub_keys = [
            format!("{loc_low} subtitle"),
            format!("{loc_low} subtitles"),
            "subtitle".to_string(),
            "subtitles".to_string(),
        ];
        let loc_kw_keys = [
            format!("{loc_low} keywords"),
            format!("{loc_low} keyword"),
            "keywords".to_string(),
            "keyword".to_string(),
        ];
        let loc_promo_keys = [
            format!("{loc_low} promotional text"),
            format!("{loc_low} promo text"),
            "promotional text".to_string(),
            "promo text".to_string(),
        ];

        let lookup_owned = |keys: &[String]| -> &str {
            let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            lookup_ordered(&sub_map, &refs)
        };

        let loc_name_body = lookup_owned(&loc_name_keys);
        let loc_sub_body = lookup_owned(&loc_sub_keys);
        let loc_kw_body = lookup_owned(&loc_kw_keys);
        let loc_promo_body = lookup_owned(&loc_promo_keys);

        let loc_name =
            extract_shared_field(&extract_labeled_blocks(loc_name_body), "Name", &locale)?;
        let loc_subtitle =
            extract_shared_field(&extract_labeled_blocks(loc_sub_body), "Subtitle", &locale)?;
        let loc_kw_blocks = extract_labeled_blocks(loc_kw_body);
        let loc_promo_blocks = extract_labeled_blocks(loc_promo_body);

        locales.push(locale.clone());
        for platform in &resolved_platforms {
            let desc_text = resolve_description(&sub_map, platform, &loc_low)?;
            if desc_text.is_empty() {
                return Err(MetadataError::Validation(format!(
                    "{locale}: missing {} Description section in {listing_filename}",
                    platform_label(platform)
                )));
            }
            let promo_text = if !loc_promo_blocks.is_empty() {
                Some(extract_platform_block(
                    &loc_promo_blocks,
                    platform,
                    "Promotional text",
                    &locale,
                )?)
            } else {
                None
            };
            let keywords = extract_platform_block(&loc_kw_blocks, platform, "Keywords", &locale)?;
            let entry = LocaleMetadata {
                locale: locale.clone(),
                platform: platform.clone(),
                name: loc_name.clone(),
                subtitle: loc_subtitle.clone(),
                keywords,
                description: desc_text,
                promotional_text: promo_text,
                whats_new: None,
            };
            validate_entry(&entry)?;
            entries.insert((platform.clone(), locale.clone()), entry);
        }
    }

    Ok(ParsedStoreDocs {
        platforms: resolved_platforms,
        locales,
        entries,
        whats_new_versions,
        review_notes,
    })
}
