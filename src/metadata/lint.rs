use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use regex::Regex;

use super::parser::{
    extract_labeled_blocks, extract_metadata_table, lookup_ordered, normalize_heading_key,
    split_headings, OrderedBlocks,
};

pub const TITLE_LIMIT: usize = 30;
pub const SUBTITLE_LIMIT: usize = 30;
pub const KEYWORDS_LIMIT: usize = 100;
pub const PROMO_LIMIT: usize = 170;
pub const MIN_KEYWORD_UTIL: usize = 90;
pub const MIN_SCREENSHOTS: usize = 8;

const FILLER_WORDS: &[&str] = &[
    "app", "apps", "free", "best", "new", "iphone", "ipad", "mac", "macos", "ios",
];
const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "at", "by", "for", "from", "in", "of", "on", "or", "the", "to", "with",
    "your",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintResult {
    pub label: String,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub info: Vec<String>,
}

impl LintResult {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            errors: Vec::new(),
            warnings: Vec::new(),
            info: Vec::new(),
        }
    }
}

fn is_cjk_locale(locale: &str) -> bool {
    let low = locale.to_ascii_lowercase();
    ["ja", "zh", "ko"]
        .iter()
        .any(|p| low == *p || low.starts_with(&format!("{p}-")))
}

pub fn tokenize(text: &str, locale: &str) -> Vec<String> {
    let is_en = locale.to_ascii_lowercase().starts_with("en");
    let re = Regex::new(r"[^\W_]+").expect("valid regex");
    let lowered = text.to_lowercase();
    re.find_iter(&lowered)
        .map(|m| m.as_str().to_string())
        .filter(|w| !(is_en && STOP_WORDS.contains(&w.as_str())))
        .collect()
}

pub fn lint_fields(
    label: &str,
    title: &str,
    subtitle: &str,
    keywords: &str,
    promo: Option<&str>,
    locale: &str,
) -> LintResult {
    let mut res = LintResult::new(label);
    let is_english = locale.to_ascii_lowercase().starts_with("en");
    let is_cjk = is_cjk_locale(locale);

    let title_len = title.chars().count();
    if title.is_empty() {
        res.errors.push("Title is empty.".to_string());
    } else if title_len > TITLE_LIMIT {
        res.errors.push(format!(
            "Title exceeds {TITLE_LIMIT} chars ({title_len}/{TITLE_LIMIT}): {title:?}"
        ));
    } else {
        res.info
            .push(format!("Title ({title_len}/{TITLE_LIMIT}): {title}"));
    }

    let subtitle_len = subtitle.chars().count();
    if subtitle.is_empty() {
        res.errors.push("Subtitle is empty.".to_string());
    } else if subtitle_len > SUBTITLE_LIMIT {
        res.errors.push(format!(
            "Subtitle exceeds {SUBTITLE_LIMIT} chars ({subtitle_len}/{SUBTITLE_LIMIT}): {subtitle:?}"
        ));
    } else {
        res.info.push(format!(
            "Subtitle ({subtitle_len}/{SUBTITLE_LIMIT}): {subtitle}"
        ));
    }

    let kw_len = keywords.chars().count();
    if keywords.is_empty() {
        res.errors.push("Keywords field is empty.".to_string());
    } else if kw_len > KEYWORDS_LIMIT {
        res.errors.push(format!(
            "Keywords exceed {KEYWORDS_LIMIT} chars ({kw_len}/{KEYWORDS_LIMIT})."
        ));
    } else {
        res.info
            .push(format!("Keywords ({kw_len}/{KEYWORDS_LIMIT}): {keywords}"));
        if !is_cjk && kw_len < MIN_KEYWORD_UTIL {
            res.warnings.push(format!(
                "Keywords under-utilized ({kw_len}/{KEYWORDS_LIMIT}; aim for >= {MIN_KEYWORD_UTIL}/100)."
            ));
        }
    }

    if let Some(promo_text) = promo {
        let promo_len = promo_text.chars().count();
        if promo_len > PROMO_LIMIT {
            res.errors.push(format!(
                "Promotional text exceeds {PROMO_LIMIT} chars ({promo_len}/{PROMO_LIMIT})."
            ));
        }
    }

    let comma_space_after = Regex::new(r",\s+").expect("valid regex");
    let comma_space_before = Regex::new(r"\s+,").expect("valid regex");
    if comma_space_after.is_match(keywords) || comma_space_before.is_match(keywords) {
        res.errors.push(
            "Keywords contain spaces around commas (remove spaces after commas to save characters)."
                .to_string(),
        );
    }
    if !keywords.is_empty() && keywords.split(',').any(str::is_empty) {
        res.errors
            .push("Keywords contain an empty comma-separated entry.".to_string());
    }

    if is_cjk {
        let mut seen = BTreeSet::new();
        let mut dups = Vec::new();
        for part in keywords.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let item = part.to_lowercase();
            if !seen.insert(item.clone()) && !dups.contains(&item) {
                dups.push(item);
            }
        }
        if !dups.is_empty() {
            res.errors.push(format!(
                "Items repeated inside Keywords field: {}",
                dups.join(", ")
            ));
        }
    } else {
        let t_tokens: BTreeSet<String> = tokenize(title, locale).into_iter().collect();
        let s_tokens: BTreeSet<String> = tokenize(subtitle, locale).into_iter().collect();
        let k_token_list = tokenize(keywords, locale);
        let k_tokens: BTreeSet<String> = k_token_list.iter().cloned().collect();

        let ts_dup: Vec<String> = t_tokens.intersection(&s_tokens).cloned().collect();
        if !ts_dup.is_empty() {
            res.errors.push(format!(
                "Words duplicated between Title and Subtitle: {}",
                ts_dup.join(", ")
            ));
        }

        let tk_dup: Vec<String> = t_tokens.intersection(&k_tokens).cloned().collect();
        if !tk_dup.is_empty() {
            res.errors.push(format!(
                "Words duplicated between Title and Keywords: {}",
                tk_dup.join(", ")
            ));
        }

        let sk_dup: Vec<String> = s_tokens.intersection(&k_tokens).cloned().collect();
        if !sk_dup.is_empty() {
            res.errors.push(format!(
                "Words duplicated between Subtitle and Keywords: {}",
                sk_dup.join(", ")
            ));
        }

        let mut seen_k = BTreeSet::new();
        let mut internal_dups = Vec::new();
        for w in &k_token_list {
            if !seen_k.insert(w.clone()) && !internal_dups.contains(w) {
                internal_dups.push(w.clone());
            }
        }
        if !internal_dups.is_empty() {
            res.errors.push(format!(
                "Words repeated inside Keywords field: {}",
                internal_dups.join(", ")
            ));
        }

        if is_english {
            let fillers: Vec<String> = k_tokens
                .iter()
                .filter(|w| FILLER_WORDS.contains(&w.as_str()))
                .cloned()
                .collect();
            if !fillers.is_empty() {
                res.warnings.push(format!(
                    "Generic filler words in Keywords (rarely worth chars): {}",
                    fillers.join(", ")
                ));
            }
        }
    }

    res
}

fn find_section<'a>(sections: &'a [(String, String)], candidates: &[&str]) -> &'a str {
    for (key, val) in sections {
        if candidates.iter().any(|c| key.contains(c)) {
            return val.as_str();
        }
    }
    ""
}

fn block_get<'a>(blocks: &'a OrderedBlocks, key: &str) -> Option<&'a str> {
    blocks
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn check_universal_shared_fields(
    doc_res: &mut LintResult,
    locale: &str,
    name_blocks: &OrderedBlocks,
    sub_blocks: &OrderedBlocks,
) {
    let prefix = if locale == "en-US" {
        String::new()
    } else {
        format!("[{locale}] ")
    };

    let mut non_watch_names: BTreeMap<&str, &str> = BTreeMap::new();
    for (k, v) in name_blocks {
        if k != "default" && !k.to_ascii_lowercase().contains("watch") {
            non_watch_names.insert(k.as_str(), v.as_str());
        }
    }
    let unique_names: BTreeSet<&str> = non_watch_names.values().copied().collect();
    if unique_names.len() > 1 {
        let pairs: Vec<String> = non_watch_names
            .iter()
            .map(|(k, v)| format!("{k}={v:?}"))
            .collect();
        doc_res.errors.push(format!(
            "{prefix}Conflicting Name values across platforms ({}): universal App Store Connect records share one appInfoLocalization Name per locale.",
            pairs.join(", ")
        ));
    }

    let mut non_watch_subs: BTreeMap<&str, &str> = BTreeMap::new();
    for (k, v) in sub_blocks {
        if k != "default" && !k.to_ascii_lowercase().contains("watch") {
            non_watch_subs.insert(k.as_str(), v.as_str());
        }
    }
    let unique_subs: BTreeSet<&str> = non_watch_subs.values().copied().collect();
    if unique_subs.len() > 1 {
        let pairs: Vec<String> = non_watch_subs
            .iter()
            .map(|(k, v)| format!("{k}={v:?}"))
            .collect();
        doc_res.errors.push(format!(
            "{prefix}Conflicting Subtitle values across platforms ({}): universal App Store Connect records share one appInfoLocalization Subtitle per locale (only Description, Keywords, Promotional Text, and What's New are per-platform).",
            pairs.join(", ")
        ));
    }
}

pub fn lint_markdown(path: &Path) -> Result<Vec<LintResult>, String> {
    let md =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let top_headings = split_headings(&md, 2);
    let mut sections: Vec<(String, String)> = Vec::new();
    for (h, b) in &top_headings {
        let key = normalize_heading_key(h);
        if let Some((_, existing)) = sections.iter_mut().find(|(k, _)| k == &key) {
            *existing = b.clone();
        } else {
            sections.push((key, b.clone()));
        }
    }

    let name_sec = {
        let exact = lookup_ordered(&sections, &["name", "app name", "title", "app title"]);
        if !exact.is_empty() {
            exact
        } else {
            find_section(&sections, &["name"])
        }
    };
    let sub_sec = {
        let exact = lookup_ordered(&sections, &["subtitle", "subtitles"]);
        if !exact.is_empty() {
            exact
        } else {
            find_section(&sections, &["subtitle"])
        }
    };
    let kw_sec = {
        let exact = lookup_ordered(&sections, &["keywords", "keyword"]);
        if !exact.is_empty() {
            exact
        } else {
            find_section(&sections, &["keyword"])
        }
    };
    let promo_sec = {
        let exact = lookup_ordered(&sections, &["promotional text", "promo text"]);
        if !exact.is_empty() {
            exact
        } else {
            find_section(&sections, &["promotional", "promo"])
        }
    };

    let mut name_blocks = extract_labeled_blocks(name_sec);
    let mut sub_blocks = extract_labeled_blocks(sub_sec);
    let mut kw_blocks = extract_labeled_blocks(kw_sec);
    let mut promo_blocks = extract_labeled_blocks(promo_sec);

    let table_meta = extract_metadata_table(find_section(&sections, &["metadata"]));
    if name_blocks.is_empty() {
        let val = lookup_ordered(&table_meta, &["app name", "name", "title"]);
        if !val.is_empty() {
            name_blocks.push(("default".to_string(), val.to_string()));
        }
    }
    if sub_blocks.is_empty() {
        let val = lookup_ordered(&table_meta, &["subtitle", "subtitles"]);
        if !val.is_empty() {
            sub_blocks.push(("default".to_string(), val.to_string()));
        }
    }
    if kw_blocks.is_empty() {
        let val = lookup_ordered(&table_meta, &["keywords", "keyword"]);
        if !val.is_empty() {
            kw_blocks.push(("default".to_string(), val.to_string()));
        }
    }
    if promo_blocks.is_empty() {
        let val = lookup_ordered(&table_meta, &["promotional text", "promo text"]);
        if !val.is_empty() {
            promo_blocks.push(("default".to_string(), val.to_string()));
        }
    }

    let mut platform_set = BTreeSet::new();
    for (k, _) in sub_blocks.iter().chain(kw_blocks.iter()) {
        if k != "default" {
            platform_set.insert(k.clone());
        }
    }
    let platforms: Vec<String> = if platform_set.is_empty() {
        vec!["default".to_string()]
    } else {
        platform_set.into_iter().collect()
    };

    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("STORE-LISTING.md");
    let mut results = Vec::new();

    for plat in &platforms {
        let title = block_get(&name_blocks, plat)
            .or_else(|| block_get(&name_blocks, "default"))
            .unwrap_or("");
        let subtitle = block_get(&sub_blocks, plat)
            .or_else(|| block_get(&sub_blocks, "default"))
            .unwrap_or("");
        let keywords = block_get(&kw_blocks, plat)
            .or_else(|| block_get(&kw_blocks, "default"))
            .unwrap_or("");
        let promo = block_get(&promo_blocks, plat).or_else(|| block_get(&promo_blocks, "default"));
        results.push(lint_fields(
            &format!("{filename} [{plat}]"),
            title,
            subtitle,
            keywords,
            promo,
            "en-US",
        ));
    }

    let mut doc_res = LintResult::new(format!("{filename} [document checks]"));
    check_universal_shared_fields(&mut doc_res, "en-US", &name_blocks, &sub_blocks);

    let locale_heading_re =
        Regex::new(r"\(([a-z]{2}(?:-[A-Za-z]{2,4})?)\)\s*$").expect("valid regex");
    for (heading, body) in &top_headings {
        let Some(caps) = locale_heading_re.captures(heading) else {
            continue;
        };
        let locale = &caps[1];
        if locale == "en-US" {
            continue;
        }
        let mut sub_map: Vec<(String, String)> = Vec::new();
        for (h, b) in split_headings(body, 3) {
            let key = normalize_heading_key(&h);
            if let Some((_, existing)) = sub_map.iter_mut().find(|(k, _)| k == &key) {
                *existing = b;
            } else {
                sub_map.push((key, b));
            }
        }
        let loc_low = locale.to_ascii_lowercase();
        let lookup_owned = |keys: &[String]| -> &str {
            let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            lookup_ordered(&sub_map, &refs)
        };

        let loc_name_blocks = extract_labeled_blocks(lookup_owned(&[
            format!("{loc_low} name"),
            format!("{loc_low} title"),
            "name".to_string(),
            "title".to_string(),
        ]));
        let loc_sub_blocks = extract_labeled_blocks(lookup_owned(&[
            format!("{loc_low} subtitle"),
            format!("{loc_low} subtitles"),
            "subtitle".to_string(),
            "subtitles".to_string(),
        ]));
        let loc_kw_blocks = extract_labeled_blocks(lookup_owned(&[
            format!("{loc_low} keywords"),
            format!("{loc_low} keyword"),
            "keywords".to_string(),
            "keyword".to_string(),
        ]));
        let loc_promo_blocks = extract_labeled_blocks(lookup_owned(&[
            format!("{loc_low} promotional text"),
            format!("{loc_low} promo text"),
            "promotional text".to_string(),
            "promo text".to_string(),
        ]));

        check_universal_shared_fields(&mut doc_res, locale, &loc_name_blocks, &loc_sub_blocks);

        let mut loc_plat_set = BTreeSet::new();
        for (k, _) in loc_sub_blocks.iter().chain(loc_kw_blocks.iter()) {
            if k != "default" {
                loc_plat_set.insert(k.clone());
            }
        }
        let loc_plats: Vec<String> = if loc_plat_set.is_empty() {
            vec!["default".to_string()]
        } else {
            loc_plat_set.into_iter().collect()
        };

        for plat in &loc_plats {
            let title = block_get(&loc_name_blocks, plat)
                .or_else(|| block_get(&loc_name_blocks, "default"))
                .unwrap_or("");
            let subtitle = block_get(&loc_sub_blocks, plat)
                .or_else(|| block_get(&loc_sub_blocks, "default"))
                .unwrap_or("");
            let keywords = block_get(&loc_kw_blocks, plat)
                .or_else(|| block_get(&loc_kw_blocks, "default"))
                .unwrap_or("");
            let promo = block_get(&loc_promo_blocks, plat)
                .or_else(|| block_get(&loc_promo_blocks, "default"));
            results.push(lint_fields(
                &format!("{filename} [{locale} / {plat}]"),
                title,
                subtitle,
                keywords,
                promo,
                locale,
            ));
        }
    }

    let shot_sec = find_section(&sections, &["screenshot"]);
    if !shot_sec.is_empty() {
        let split_re = Regex::new(r"\n\s*\n").expect("valid regex");
        let header_re = Regex::new(r"(?mi)^\|\s*Order\s*\|\s*([^|]+)\|").expect("valid regex");
        let row_re = Regex::new(r"(?m)^\|\s*\d+\s*\|").expect("valid regex");
        let numbered_re = Regex::new(r"(?m)^\s*\d+\.\s+\S").expect("valid regex");

        let mut counted_tables = 0usize;
        for tbl in split_re.split(shot_sec) {
            let Some(header) = header_re.captures(tbl) else {
                continue;
            };
            counted_tables += 1;
            let plat_name = header[1].trim();
            if plat_name.to_ascii_lowercase().contains("watch") {
                continue;
            }
            let rows = row_re.find_iter(tbl).count();
            if rows < MIN_SCREENSHOTS {
                doc_res.warnings.push(format!(
                    "{plat_name} screenshot set has {rows} frames (aim for {MIN_SCREENSHOTS}–10 with keyword-aligned captions)."
                ));
            }
        }
        if counted_tables == 0 {
            let numbered_items = numbered_re.find_iter(shot_sec).count();
            if numbered_items < MIN_SCREENSHOTS {
                doc_res.warnings.push(format!(
                    "Screenshot list has {numbered_items} items (aim for {MIN_SCREENSHOTS}–10 with keyword-aligned captions)."
                ));
            }
        }
    } else {
        doc_res
            .warnings
            .push("No 'Screenshot captions' section found.".to_string());
    }

    let preview_sec = find_section(&sections, &["app preview", "preview video"]);
    let preview_fallback_re =
        Regex::new(r"(?i)app preview\s+video|preview\s+video\s+is\s+optional|defer.*preview")
            .expect("valid regex");
    if preview_sec.is_empty() && !preview_fallback_re.is_match(&md) {
        doc_res.warnings.push(
            "No 'App Preview video' section found (plan a ~15s muted preview video or record an explicit deferral)."
                .to_string(),
        );
    }

    let es_mx_re = Regex::new(r"(?i)\bes-MX\b|Spanish\s*\(Mexico\)").expect("valid regex");
    if !es_mx_re.is_match(&md) {
        doc_res.warnings.push(
            "No es-MX (Spanish - Mexico) secondary US localization found (free extra 160 indexed chars in US App Store)."
                .to_string(),
        );
    }

    if !doc_res.errors.is_empty() || !doc_res.warnings.is_empty() {
        results.push(doc_res);
    }

    Ok(results)
}

pub fn print_lint_results(results: &[LintResult], strict: bool, out: &mut dyn Write) -> i32 {
    let mut total_errors = 0usize;
    let mut total_warnings = 0usize;

    for r in results {
        let _ = writeln!(out, "=== {} ===", r.label);
        for line in &r.info {
            let _ = writeln!(out, "  OK   {line}");
        }
        for line in &r.warnings {
            let _ = writeln!(out, "  WARN {line}");
            total_warnings += 1;
        }
        for line in &r.errors {
            let _ = writeln!(out, "  ERR  {line}");
            total_errors += 1;
        }
    }

    let _ = writeln!(
        out,
        "\nSummary: {total_errors} error(s), {total_warnings} warning(s)"
    );
    if total_errors > 0 || (strict && total_warnings > 0) {
        1
    } else {
        0
    }
}
