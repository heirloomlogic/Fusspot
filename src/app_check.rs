use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use regex::Regex;
use thiserror::Error;

const SKIPPED_DIRS: &[&str] = &[
    "build",
    "DerivedData",
    "Pods",
    "Carthage",
    "target",
    "node_modules",
    "SourcePackages",
    "Tests",
    "tests",
    "UITests",
    "uitests",
    "UnitTests",
];

const SKIPPED_DIR_EXTENSIONS: &[&str] = &[
    ".xcodeproj",
    ".xcworkspace",
    ".xcassets",
    ".xcarchive",
    ".app",
    ".framework",
    ".xcframework",
    ".bundle",
];

#[derive(Debug, Error)]
pub enum AppCheckError {
    #[error("target directory not found or not a directory: {0}")]
    InvalidDirectory(PathBuf),
    #[error("configured app source directory not found or not a directory: {0}")]
    SourceDirNotFound(PathBuf),
    #[error("unknown platform '{0}'; expected mac, ios, tv, or watch")]
    UnknownPlatform(String),
    #[error("failed to access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone)]
pub struct AppCheckOptions {
    pub repo_root: PathBuf,
    pub source_dirs: Vec<PathBuf>,
    pub platforms: Vec<String>,
    pub check_review_prompt: bool,
    pub check_redeem_code: bool,
    pub review_prompt_patterns: Vec<String>,
    pub redeem_code_patterns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceMatch {
    pub path: PathBuf,
    pub line: usize,
    pub signal: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckStatus {
    Passed {
        evidence: Vec<EvidenceMatch>,
    },
    Skipped {
        reason: String,
    },
    Warned {
        summary: String,
        guidance: String,
        partial_evidence: Vec<EvidenceMatch>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckFinding {
    pub name: &'static str,
    pub status: CheckStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppCheckReport {
    pub files_scanned: usize,
    pub findings: Vec<CheckFinding>,
}

impl AppCheckReport {
    pub fn has_warnings(&self) -> bool {
        self.findings
            .iter()
            .any(|f| matches!(f.status, CheckStatus::Warned { .. }))
    }

    pub fn warning_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| matches!(f.status, CheckStatus::Warned { .. }))
            .count()
    }

    pub fn format_summary(&self) -> String {
        let mut out = String::new();
        for finding in &self.findings {
            match &finding.status {
                CheckStatus::Passed { evidence } => {
                    let _ = writeln!(
                        out,
                        "OK   {} ({})",
                        finding.name,
                        format_evidence_brief(evidence)
                    );
                }
                CheckStatus::Skipped { reason } => {
                    let _ = writeln!(out, "SKIP {} ({reason})", finding.name);
                }
                CheckStatus::Warned {
                    summary,
                    guidance,
                    partial_evidence,
                } => {
                    let _ = writeln!(out, "WARN {}: {summary}", finding.name);
                    let _ = writeln!(out, "     {guidance}");
                    if !partial_evidence.is_empty() {
                        let _ = writeln!(
                            out,
                            "     partial evidence: {}",
                            format_evidence_brief(partial_evidence)
                        );
                    }
                }
            }
        }
        let _ = writeln!(
            out,
            "\nApp inspection summary: {} Swift file(s) scanned, {} warning(s)",
            self.files_scanned,
            self.warning_count()
        );
        out
    }

    pub fn format_hard_warning(&self) -> String {
        if !self.has_warnings() {
            return String::new();
        }
        let mut out = String::new();
        let _ = writeln!(
            out,
            "========================================================================"
        );
        let _ = writeln!(
            out,
            "WARNING: App inspection found {} missing release safeguard(s)",
            self.warning_count()
        );
        let _ = writeln!(
            out,
            "         (scanned {} Swift file(s))",
            self.files_scanned
        );
        let _ = writeln!(
            out,
            "========================================================================"
        );

        let mut warned_names = Vec::new();
        for finding in &self.findings {
            if let CheckStatus::Warned {
                summary,
                guidance,
                partial_evidence,
            } = &finding.status
            {
                warned_names.push(finding.name);
                let _ = writeln!(out, "  - {}: {summary}", finding.name);
                let _ = writeln!(out, "    {guidance}");
                if !partial_evidence.is_empty() {
                    let _ = writeln!(
                        out,
                        "    partial evidence: {}",
                        format_evidence_brief(partial_evidence)
                    );
                }
            }
        }

        let waive_hint = warned_names
            .iter()
            .map(|name| format!("{name} = false"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "\nTo waive intentionally in fusspot.toml under [checks], set: {waive_hint}"
        );
        out
    }
}

fn format_evidence_brief(evidence: &[EvidenceMatch]) -> String {
    let shown: Vec<String> = evidence
        .iter()
        .take(3)
        .map(|m| format!("{}:{} [{}]", m.path.display(), m.line, m.signal))
        .collect();
    if evidence.len() > 3 {
        format!("{} (+{} more)", shown.join(", "), evidence.len() - 3)
    } else {
        shown.join(", ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedSwift {
    pub code_only: String,
    pub code_and_strings: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LexContext {
    LineComment,
    BlockComment { depth: usize },
    String { multiline: bool, hashes: usize },
    Interp { paren_depth: usize },
}

fn push_char_both(code_only: &mut String, code_and_strings: &mut String, a: char, b: char) {
    code_only.push(a);
    code_and_strings.push(b);
}

fn blank_preserving_newline(ch: char) -> char {
    if ch == '\n' {
        '\n'
    } else {
        ' '
    }
}

fn count_char_run(chars: &[char], start: usize, target: char) -> usize {
    let mut count = 0;
    while start + count < chars.len() && chars[start + count] == target {
        count += 1;
    }
    count
}

fn has_exact_quotes_and_hashes(chars: &[char], start: usize, quotes: usize, hashes: usize) -> bool {
    if start + quotes + hashes > chars.len() {
        return false;
    }
    chars[start..start + quotes].iter().all(|&c| c == '"')
        && chars[start + quotes..start + quotes + hashes]
            .iter()
            .all(|&c| c == '#')
}

/// Strip Swift comments (and optionally string literal bodies) while preserving exact `\n` line counts.
pub fn sanitize_swift(src: &str) -> SanitizedSwift {
    let chars: Vec<char> = src.chars().collect();
    let mut code_only = String::with_capacity(src.len());
    let mut code_and_strings = String::with_capacity(src.len());
    let mut stack: Vec<LexContext> = Vec::new();
    let mut i = 0usize;

    while i < chars.len() {
        match stack.last_mut() {
            Some(LexContext::LineComment) => {
                let ch = chars[i];
                if ch == '\n' {
                    stack.pop();
                    push_char_both(&mut code_only, &mut code_and_strings, '\n', '\n');
                } else {
                    push_char_both(&mut code_only, &mut code_and_strings, ' ', ' ');
                }
                i += 1;
            }
            Some(LexContext::BlockComment { depth }) => {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    *depth += 1;
                    push_char_both(&mut code_only, &mut code_and_strings, ' ', ' ');
                    push_char_both(&mut code_only, &mut code_and_strings, ' ', ' ');
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    *depth -= 1;
                    push_char_both(&mut code_only, &mut code_and_strings, ' ', ' ');
                    push_char_both(&mut code_only, &mut code_and_strings, ' ', ' ');
                    i += 2;
                    if *depth == 0 {
                        stack.pop();
                    }
                } else {
                    let blank = blank_preserving_newline(chars[i]);
                    push_char_both(&mut code_only, &mut code_and_strings, blank, blank);
                    i += 1;
                }
            }
            Some(LexContext::String { multiline, hashes }) => {
                let is_multiline = *multiline;
                let hash_count = *hashes;
                let ch = chars[i];

                if !is_multiline && ch == '\n' {
                    stack.pop();
                    push_char_both(&mut code_only, &mut code_and_strings, '\n', '\n');
                    i += 1;
                    continue;
                }

                // Check for Swift string escape (`\` followed by `hash_count` `#` characters).
                if ch == '\\'
                    && i + hash_count < chars.len()
                    && chars[i + 1..i + 1 + hash_count].iter().all(|&c| c == '#')
                {
                    let after = i + 1 + hash_count;
                    if after < chars.len() {
                        if chars[after] == '(' {
                            for &c in &chars[i..=after] {
                                push_char_both(&mut code_only, &mut code_and_strings, ' ', c);
                            }
                            stack.push(LexContext::Interp { paren_depth: 1 });
                            i = after + 1;
                            continue;
                        }
                        for &c in &chars[i..=after] {
                            push_char_both(
                                &mut code_only,
                                &mut code_and_strings,
                                blank_preserving_newline(c),
                                c,
                            );
                        }
                        i = after + 1;
                        continue;
                    }
                }

                let closing_quotes = if is_multiline { 3 } else { 1 };
                if ch == '"' && has_exact_quotes_and_hashes(&chars, i, closing_quotes, hash_count) {
                    let end = i + closing_quotes + hash_count;
                    for &c in &chars[i..end] {
                        push_char_both(&mut code_only, &mut code_and_strings, ' ', c);
                    }
                    stack.pop();
                    i = end;
                    continue;
                }

                push_char_both(
                    &mut code_only,
                    &mut code_and_strings,
                    blank_preserving_newline(ch),
                    ch,
                );
                i += 1;
            }
            Some(LexContext::Interp { paren_depth }) => {
                if chars[i] == '(' {
                    *paren_depth += 1;
                    push_char_both(&mut code_only, &mut code_and_strings, '(', '(');
                    i += 1;
                    continue;
                }
                if chars[i] == ')' {
                    *paren_depth -= 1;
                    if *paren_depth == 0 {
                        stack.pop();
                        push_char_both(&mut code_only, &mut code_and_strings, ' ', ')');
                    } else {
                        push_char_both(&mut code_only, &mut code_and_strings, ')', ')');
                    }
                    i += 1;
                    continue;
                }
                advance_code_token(
                    &chars,
                    &mut i,
                    &mut stack,
                    &mut code_only,
                    &mut code_and_strings,
                );
            }
            None => {
                advance_code_token(
                    &chars,
                    &mut i,
                    &mut stack,
                    &mut code_only,
                    &mut code_and_strings,
                );
            }
        }
    }

    SanitizedSwift {
        code_only,
        code_and_strings,
    }
}

fn advance_code_token(
    chars: &[char],
    i: &mut usize,
    stack: &mut Vec<LexContext>,
    code_only: &mut String,
    code_and_strings: &mut String,
) {
    let idx = *i;
    if chars[idx] == '/' && chars.get(idx + 1) == Some(&'/') {
        stack.push(LexContext::LineComment);
        push_char_both(code_only, code_and_strings, ' ', ' ');
        push_char_both(code_only, code_and_strings, ' ', ' ');
        *i += 2;
        return;
    }
    if chars[idx] == '/' && chars.get(idx + 1) == Some(&'*') {
        stack.push(LexContext::BlockComment { depth: 1 });
        push_char_both(code_only, code_and_strings, ' ', ' ');
        push_char_both(code_only, code_and_strings, ' ', ' ');
        *i += 2;
        return;
    }

    let hash_count = if chars[idx] == '#' {
        count_char_run(chars, idx, '#')
    } else {
        0
    };
    let quote_start = idx + hash_count;
    if quote_start < chars.len() && chars[quote_start] == '"' {
        let is_multiline = quote_start + 2 < chars.len()
            && chars[quote_start + 1] == '"'
            && chars[quote_start + 2] == '"';
        let quote_count = if is_multiline { 3 } else { 1 };
        let open_end = quote_start + quote_count;
        for &c in &chars[idx..open_end] {
            push_char_both(code_only, code_and_strings, ' ', c);
        }
        stack.push(LexContext::String {
            multiline: is_multiline,
            hashes: hash_count,
        });
        *i = open_end;
        return;
    }

    let ch = chars[idx];
    push_char_both(code_only, code_and_strings, ch, ch);
    *i += 1;
}

pub fn normalize_platform_name(raw: &str) -> Result<&'static str, AppCheckError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mac" | "macos" | "osx" => Ok("mac"),
        "ios" | "ipados" | "iphone" | "ipad" => Ok("ios"),
        "tv" | "tvos" | "appletv" => Ok("tv"),
        "watch" | "watchos" => Ok("watch"),
        _ => Err(AppCheckError::UnknownPlatform(raw.trim().to_string())),
    }
}

fn should_skip_dir(name: &str) -> bool {
    name.starts_with('.')
        || SKIPPED_DIRS.contains(&name)
        || name.ends_with("Tests")
        || name.ends_with("UITests")
        || SKIPPED_DIR_EXTENSIONS.iter().any(|ext| name.ends_with(ext))
}

fn should_scan_swift_file(name: &str) -> bool {
    name.ends_with(".swift")
        && name != "Package.swift"
        && !name.ends_with("Tests.swift")
        && !name.ends_with("UITests.swift")
}

fn collect_swift_files_in_dir(
    dir: &Path,
    seen_canonical: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) -> Result<(), AppCheckError> {
    let rd = fs::read_dir(dir).map_err(|source| AppCheckError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut entries = Vec::new();
    for item in rd {
        let entry = item.map_err(|source| AppCheckError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| AppCheckError::Io {
            path: path.clone(),
            source,
        })?;
        entries.push((name, path, file_type));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path, file_type) in entries {
        if file_type.is_dir() {
            if !should_skip_dir(&name) {
                collect_swift_files_in_dir(&path, seen_canonical, out)?;
            }
        } else if file_type.is_file() && should_scan_swift_file(&name) {
            let dedup_key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if seen_canonical.insert(dedup_key) {
                out.push(path);
            }
        }
    }
    Ok(())
}

fn discover_swift_files(opts: &AppCheckOptions) -> Result<Vec<PathBuf>, AppCheckError> {
    if !opts.repo_root.is_dir() {
        return Err(AppCheckError::InvalidDirectory(opts.repo_root.clone()));
    }

    let roots: Vec<PathBuf> = if opts.source_dirs.is_empty() {
        vec![opts.repo_root.clone()]
    } else {
        let mut resolved = Vec::with_capacity(opts.source_dirs.len());
        for dir in &opts.source_dirs {
            let abs = if dir.is_absolute() {
                dir.clone()
            } else {
                opts.repo_root.join(dir)
            };
            if !abs.is_dir() {
                return Err(AppCheckError::SourceDirNotFound(abs));
            }
            resolved.push(abs);
        }
        resolved
    };

    let mut seen_canonical = HashSet::new();
    let mut files = Vec::new();
    for root in roots {
        collect_swift_files_in_dir(&root, &mut seen_canonical, &mut files)?;
    }
    Ok(files)
}

fn line_number_at(text: &str, byte_offset: usize) -> usize {
    1 + text[..byte_offset].bytes().filter(|&b| b == b'\n').count()
}

fn relative_display_path(repo_root: &Path, file_path: &Path) -> PathBuf {
    if let Ok(rel) = file_path.strip_prefix(repo_root) {
        return rel.to_path_buf();
    }
    if let (Ok(canon_root), Ok(canon_file)) =
        (fs::canonicalize(repo_root), fs::canonicalize(file_path))
    {
        if let Ok(rel) = canon_file.strip_prefix(&canon_root) {
            return rel.to_path_buf();
        }
    }
    file_path.to_path_buf()
}

fn record_regex_matches(
    text: &str,
    rel_path: &Path,
    rules: &[(&str, Regex)],
    seen_lines: &mut HashSet<(PathBuf, usize, String)>,
    out: &mut Vec<EvidenceMatch>,
) {
    for (signal, re) in rules {
        for m in re.find_iter(text) {
            let line = line_number_at(text, m.start());
            let key = (rel_path.to_path_buf(), line, (*signal).to_string());
            if seen_lines.insert(key) {
                out.push(EvidenceMatch {
                    path: rel_path.to_path_buf(),
                    line,
                    signal: (*signal).to_string(),
                });
            }
        }
    }
}

fn record_custom_matches(
    text: &str,
    rel_path: &Path,
    patterns: &[String],
    seen_lines: &mut HashSet<(PathBuf, usize, String)>,
    out: &mut Vec<EvidenceMatch>,
) {
    for pat in patterns {
        let signal = format!("custom:{pat}");
        for (idx, _) in text.match_indices(pat.as_str()) {
            let line = line_number_at(text, idx);
            let key = (rel_path.to_path_buf(), line, signal.clone());
            if seen_lines.insert(key) {
                out.push(EvidenceMatch {
                    path: rel_path.to_path_buf(),
                    line,
                    signal: signal.clone(),
                });
            }
        }
    }
}

fn clean_custom_patterns(raw: &[String]) -> Vec<String> {
    raw.iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Inspect Swift source files for Review Request and Redeem Code capabilities.
pub fn check_app(opts: &AppCheckOptions) -> Result<AppCheckReport, AppCheckError> {
    let mut normalized_platforms = BTreeSet::new();
    for raw in &opts.platforms {
        normalized_platforms.insert(normalize_platform_name(raw)?);
    }

    let swift_files = discover_swift_files(opts)?;
    let files_scanned = swift_files.len();

    let platforms_unspecified = normalized_platforms.is_empty();
    let targets_ios = normalized_platforms.contains("ios");
    let targets_mac = normalized_platforms.contains("mac");
    let applicable = platforms_unspecified || targets_ios || targets_mac;

    let need_scan = applicable && (opts.check_review_prompt || opts.check_redeem_code);

    let review_rules = [
        (
            "@Environment(\\.requestReview)",
            Regex::new(r"\\\.requestReview\b").expect("valid regex"),
        ),
        (
            "AppStore.requestReview",
            Regex::new(r"\bAppStore\s*\.\s*requestReview\b").expect("valid regex"),
        ),
        (
            "SKStoreReviewController.requestReview",
            Regex::new(r"\bSKStoreReviewController\s*\.\s*requestReview\b").expect("valid regex"),
        ),
        (
            ".reviewPrompt(controller:)",
            Regex::new(r"\.reviewPrompt\s*\(\s*controller\s*:").expect("valid regex"),
        ),
        (
            ".requestReviewIfEligible(in:)",
            Regex::new(r"\.requestReviewIfEligible\s*\(\s*in\s*:").expect("valid regex"),
        ),
    ];
    let review_partial_rules = [
        (
            "ReviewPromptController",
            Regex::new(r"\bReviewPromptController\b").expect("valid regex"),
        ),
        (
            ".reviewPromptController(",
            Regex::new(r"\.reviewPromptController\s*\(").expect("valid regex"),
        ),
        (
            "@Environment(\\.reviewPromptController)",
            Regex::new(r"\\\.reviewPromptController\b").expect("valid regex"),
        ),
        (
            ".requestReviewIfEligible()",
            Regex::new(r"\.requestReviewIfEligible\s*\(\s*\)").expect("valid regex"),
        ),
    ];
    let redeem_cross_platform_rules = [
        (
            "RedeemCodeButton(",
            Regex::new(r"\bRedeemCodeButton(?:\s*<(?:[^<>]|<[^<>]*>)+>)?(?:\s*\.\s*init)?\s*\(")
                .expect("valid regex"),
        ),
        (
            ".redeemCodeSheet(",
            Regex::new(r"\.redeemCodeSheet\s*\(").expect("valid regex"),
        ),
        (
            ".openRedeemCode(",
            Regex::new(r"\.openRedeemCode\s*\(").expect("valid regex"),
        ),
        (
            "RedeemCodeURL",
            Regex::new(r"\bRedeemCodeURL\s*\.\s*(?:url\s*\(|baseURL\b)").expect("valid regex"),
        ),
        (
            "presentOfferCodeRedeemSheet(from:",
            Regex::new(r"\bpresentOfferCodeRedeemSheet\s*\(\s*from\s*:").expect("valid regex"),
        ),
    ];
    let redeem_ios_rules = [
        (
            ".offerCodeRedemption(",
            Regex::new(r"\.offerCodeRedemption\s*\(").expect("valid regex"),
        ),
        (
            "presentOfferCodeRedeemSheet(in:",
            Regex::new(r"\bpresentOfferCodeRedeemSheet\s*\(\s*in\s*:").expect("valid regex"),
        ),
        (
            "presentCodeRedemptionSheet(",
            Regex::new(r"\bpresentCodeRedemptionSheet\s*\(").expect("valid regex"),
        ),
    ];
    let redeem_url_rules = [
        (
            "apps.apple.com/redeem",
            Regex::new(r"(?i)apps\.apple\.com/redeem\b").expect("valid regex"),
        ),
        (
            "freeProductCodeWizard",
            Regex::new(r"(?i)\bfreeProductCodeWizard\b").expect("valid regex"),
        ),
    ];

    let review_custom_patterns = clean_custom_patterns(&opts.review_prompt_patterns);
    let redeem_custom_patterns = clean_custom_patterns(&opts.redeem_code_patterns);

    let mut review_matches = Vec::new();
    let mut review_partial_matches = Vec::new();
    let mut redeem_cross_platform_matches = Vec::new();
    let mut redeem_ios_matches = Vec::new();
    let mut redeem_url_matches = Vec::new();
    let mut redeem_custom_matches = Vec::new();
    let mut seen_lines = HashSet::new();

    if need_scan {
        for file_path in &swift_files {
            let content = fs::read_to_string(file_path).map_err(|source| AppCheckError::Io {
                path: file_path.clone(),
                source,
            })?;
            let sanitized = sanitize_swift(&content);
            let rel = relative_display_path(&opts.repo_root, file_path);

            if opts.check_review_prompt {
                record_regex_matches(
                    &sanitized.code_only,
                    &rel,
                    &review_rules,
                    &mut seen_lines,
                    &mut review_matches,
                );
                record_regex_matches(
                    &sanitized.code_only,
                    &rel,
                    &review_partial_rules,
                    &mut seen_lines,
                    &mut review_partial_matches,
                );
                record_custom_matches(
                    &sanitized.code_and_strings,
                    &rel,
                    &review_custom_patterns,
                    &mut seen_lines,
                    &mut review_matches,
                );
            }

            if opts.check_redeem_code {
                record_regex_matches(
                    &sanitized.code_only,
                    &rel,
                    &redeem_cross_platform_rules,
                    &mut seen_lines,
                    &mut redeem_cross_platform_matches,
                );
                record_regex_matches(
                    &sanitized.code_only,
                    &rel,
                    &redeem_ios_rules,
                    &mut seen_lines,
                    &mut redeem_ios_matches,
                );
                record_regex_matches(
                    &sanitized.code_and_strings,
                    &rel,
                    &redeem_url_rules,
                    &mut seen_lines,
                    &mut redeem_url_matches,
                );
                record_custom_matches(
                    &sanitized.code_and_strings,
                    &rel,
                    &redeem_custom_patterns,
                    &mut seen_lines,
                    &mut redeem_custom_matches,
                );
            }
        }
    }

    let review_finding = CheckFinding {
        name: "review_prompt",
        status: if !opts.check_review_prompt {
            CheckStatus::Skipped {
                reason: "disabled in configuration".to_string(),
            }
        } else if !applicable {
            CheckStatus::Skipped {
                reason: "not applicable to watchOS/tvOS-only targets".to_string(),
            }
        } else if !review_matches.is_empty() {
            CheckStatus::Passed {
                evidence: review_matches,
            }
        } else if !review_partial_matches.is_empty() {
            CheckStatus::Warned {
                summary: "Found ReviewPromptController usage, but no review prompt presentation wiring.".to_string(),
                guidance: "Attach .reviewPrompt(controller:) to your root SwiftUI view (which also injects \\.reviewPromptController), or call .requestReviewIfEligible(in:) imperatively (or use StoreKit directly, add custom helpers to [checks].review_prompt_patterns, or waive with review_prompt = false).".to_string(),
                partial_evidence: review_partial_matches,
            }
        } else {
            CheckStatus::Warned {
                summary: "No in-app Review Request implementation found.".to_string(),
                guidance: "Add HeirloomCore ReviewPrompt (.reviewPrompt(controller:) or .requestReviewIfEligible(in:)) or StoreKit (@Environment(\\.requestReview) / AppStore.requestReview(in:)) after positive engagement (or add custom helpers to [checks].review_prompt_patterns, or waive with review_prompt = false).".to_string(),
                partial_evidence: Vec::new(),
            }
        },
    };

    let redeem_finding = CheckFinding {
        name: "redeem_code",
        status: if !opts.check_redeem_code {
            CheckStatus::Skipped {
                reason: "disabled in configuration".to_string(),
            }
        } else if !applicable {
            CheckStatus::Skipped {
                reason: "not applicable to watchOS/tvOS-only targets".to_string(),
            }
        } else if !redeem_custom_matches.is_empty() {
            let mut evidence = redeem_cross_platform_matches;
            evidence.extend(redeem_ios_matches);
            evidence.extend(redeem_url_matches);
            evidence.extend(redeem_custom_matches);
            CheckStatus::Passed { evidence }
        } else if targets_mac {
            if !redeem_cross_platform_matches.is_empty() || !redeem_url_matches.is_empty() {
                let mut evidence = redeem_cross_platform_matches;
                evidence.extend(redeem_ios_matches);
                evidence.extend(redeem_url_matches);
                CheckStatus::Passed { evidence }
            } else if !redeem_ios_matches.is_empty() {
                CheckStatus::Warned {
                    summary: "Found iOS-only StoreKit offer-code redemption, but no macOS Redeem Code path.".to_string(),
                    guidance: "StoreKit's .offerCodeRedemption and presentOfferCodeRedeemSheet(in:) APIs are unavailable on macOS; use presentOfferCodeRedeemSheet(from:) (macOS 15+ NSViewController / macOS 27+ NSWindow), HeirloomCore's RedeemCodeButton / .redeemCodeSheet(...) / .openRedeemCode(...) / RedeemCodeURL, or open \"https://apps.apple.com/redeem\" via openURL/NSWorkspace on macOS (or add custom helpers to [checks].redeem_code_patterns, or waive with redeem_code = false).".to_string(),
                    partial_evidence: redeem_ios_matches,
                }
            } else {
                CheckStatus::Warned {
                    summary: "No in-app Redeem Code implementation found for iOS or macOS.".to_string(),
                    guidance: "Add HeirloomCore's RedeemCodeButton or .redeemCodeSheet(...) from StoreKitPaywall (cross-platform), presentOfferCodeRedeemSheet(from:) (macOS 15+ NSViewController / macOS 27+ NSWindow / OS 27+ UIViewController), or StoreKit .offerCodeRedemption(isPresented:) / presentOfferCodeRedeemSheet(in:) on iOS with \"https://apps.apple.com/redeem\" on macOS (or waive with redeem_code = false if the app has no offer codes/IAP).".to_string(),
                    partial_evidence: Vec::new(),
                }
            }
        } else {
            let mut evidence = redeem_cross_platform_matches;
            evidence.extend(redeem_ios_matches);
            evidence.extend(redeem_url_matches);
            if !evidence.is_empty() {
                CheckStatus::Passed { evidence }
            } else {
                CheckStatus::Warned {
                    summary: "No in-app Redeem Code implementation found.".to_string(),
                    guidance: "Add HeirloomCore's RedeemCodeButton or .redeemCodeSheet(...) from StoreKitPaywall, or StoreKit .offerCodeRedemption(isPresented:) / presentOfferCodeRedeemSheet(in:) or \"https://apps.apple.com/redeem\" (or waive with redeem_code = false if the app has no offer codes/IAP).".to_string(),
                    partial_evidence: Vec::new(),
                }
            }
        },
    };

    Ok(AppCheckReport {
        files_scanned,
        findings: vec![review_finding, redeem_finding],
    })
}

/// Present app-inspection warnings and require explicit confirmation (defaulting to No).
pub fn confirm_hard_warning<R: BufRead, W: Write>(
    report: &AppCheckReport,
    is_interactive: bool,
    reader: &mut R,
    writer: &mut W,
) -> std::io::Result<bool> {
    write!(writer, "{}", report.format_hard_warning())?;
    if !is_interactive {
        writeln!(
            writer,
            "Refusing to proceed in non-interactive mode (default: No). Pass --allow-app-warnings (or ALLOW_APP_WARNINGS=1), or waive in fusspot.toml under [checks]."
        )?;
        writer.flush()?;
        return Ok(false);
    }

    write!(writer, "Proceed anyway? [y/N]: ")?;
    writer.flush()?;
    let mut line = String::new();
    let bytes = reader.read_line(&mut line)?;
    if bytes == 0 {
        return Ok(false);
    }
    let answer = line.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes"))
}
