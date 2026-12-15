use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

use regex::Regex;
use thiserror::Error;

use crate::config::{FusspotConfig, DEFAULT_TEST_TIMEOUT_SECS};

pub const DEFAULT_ARCHIVE_FLAGS: &[&str] = &[
    "-skipPackagePluginValidation",
    "-skipMacroValidation",
    "-onlyUsePackageVersionsFromResolvedFile",
];

const CANONICAL_PLATFORMS: &[&str] = &["mac", "ios", "tv", "watch"];
const STORE_PLATFORMS: &[&str] = &["mac", "ios", "tv"];

#[derive(Debug, Error)]
pub enum InitError {
    #[error("target directory not found or not a directory: {0}")]
    InvalidDirectory(PathBuf),
    #[error("configuration already exists at {0} (pass --force to overwrite)")]
    AlreadyExists(PathBuf),
    #[error("unknown platform '{0}'; expected mac, ios, tv, or watch")]
    UnknownPlatform(String),
    #[error("failed to access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("internal error: generated invalid fusspot.toml: {0}")]
    InvalidGeneratedConfig(String),
}

#[derive(Debug, Clone)]
pub struct InitOptions {
    pub repo_dir: PathBuf,
    pub output_path: PathBuf,
    pub bundle_id: Option<String>,
    pub team_id: Option<String>,
    pub asc_app_id: Option<String>,
    pub project: Option<PathBuf>,
    pub scheme: Option<String>,
    pub platforms: Vec<String>,
    pub test_timeout: Option<u64>,
    pub force: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedPlatform {
    pub name: String,
    pub scheme: String,
    pub min_runtime: Option<String>,
    pub product_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedProject {
    pub app_name: String,
    pub bundle_id: String,
    pub bundle_id_is_placeholder: bool,
    pub team_id: String,
    pub team_id_is_placeholder: bool,
    pub asc_app_id: Option<String>,
    pub project: PathBuf,
    pub project_exists: bool,
    pub xcodegen_spec: Option<PathBuf>,
    pub platforms: Vec<DetectedPlatform>,
    pub test_timeout: u64,
    pub string_catalog: Option<PathBuf>,
    pub store_listing: Option<PathBuf>,
    pub store_submission: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitResult {
    pub output_path: PathBuf,
    pub overwrote: bool,
    pub dry_run: bool,
    pub rendered: String,
    pub detected: DetectedProject,
}

pub fn normalize_init_platform(raw: &str) -> Result<&'static str, InitError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mac" | "macos" | "osx" => Ok("mac"),
        "ios" | "ipados" | "iphone" | "ipad" => Ok("ios"),
        "tv" | "tvos" | "appletv" => Ok("tv"),
        "watch" | "watchos" => Ok("watch"),
        _ => Err(InitError::UnknownPlatform(raw.trim().to_string())),
    }
}

fn order_platforms(raw_platforms: impl IntoIterator<Item = String>) -> Vec<String> {
    let set: BTreeSet<String> = raw_platforms.into_iter().collect();
    CANONICAL_PLATFORMS
        .iter()
        .filter(|&&p| set.contains(p))
        .map(|&p| p.to_string())
        .collect()
}

fn is_ignored_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "build" | "DerivedData" | "Pods" | "Carthage" | "target" | "node_modules"
        )
}

fn format_toml_path(path: &Path) -> String {
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::RootDir => parts.push(String::new()),
            other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }
    if parts.is_empty() {
        ".".to_string()
    } else if parts[0].is_empty() {
        format!("/{}", parts[1..].join("/"))
    } else {
        parts.join("/")
    }
}

fn toml_quote(val: &str) -> String {
    toml::Value::String(val.to_string()).to_string()
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn clean_setting_value(raw: &str) -> Option<String> {
    let trimmed = strip_yaml_comment(raw).trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed)
        .trim();
    if unquoted.is_empty() || unquoted.contains('$') {
        None
    } else {
        Some(unquoted.to_string())
    }
}

fn normalize_min_runtime(raw: &str) -> Option<String> {
    let cleaned = raw.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    if cleaned.is_empty() || cleaned.contains('$') {
        return None;
    }
    let parts: Vec<&str> = cleaned.split('.').collect();
    if parts.is_empty() || parts.len() > 3 || parts.iter().any(|p| p.parse::<u64>().is_err()) {
        return None;
    }
    if parts.len() == 1 {
        Some(format!("{}.0", parts[0]))
    } else {
        Some(format!("{}.{}", parts[0], parts[1]))
    }
}

fn sanitize_bundle_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if cleaned.is_empty() {
        "app".to_string()
    } else {
        cleaned
    }
}

fn is_non_app_bundle_id(bundle_id: &str) -> bool {
    const SUFFIX_TOKENS: &[&str] = &[
        "tests",
        "uitests",
        "widget",
        "extension",
        "watchkitapp",
        "watchkitextension",
        "intent",
        "notification",
    ];
    const EXACT_SEGMENT_TOKENS: &[&str] =
        &["share", "today", "quicklook", "spotlight", "thumbnail"];

    bundle_id
        .split('.')
        .map(|seg| seg.trim().to_ascii_lowercase())
        .any(|seg| {
            SUFFIX_TOKENS
                .iter()
                .any(|tok| seg == *tok || seg.ends_with(tok))
                || EXACT_SEGMENT_TOKENS.contains(&seg.as_str())
        })
}

fn pick_primary_bundle_id(candidates: &[String]) -> Option<String> {
    let mut valid: Vec<String> = Vec::new();
    for cand in candidates {
        let trimmed = cand.trim();
        if !trimmed.is_empty() && !trimmed.contains('$') && !valid.iter().any(|v| v == trimmed) {
            valid.push(trimmed.to_string());
        }
    }
    if valid.is_empty() {
        return None;
    }
    let app_only: Vec<String> = valid
        .iter()
        .filter(|id| !is_non_app_bundle_id(id))
        .cloned()
        .collect();
    let pool = if app_only.is_empty() { valid } else { app_only };
    pool.into_iter().min_by(|a, b| {
        let key_a = (a.split('.').count(), a.len(), a.as_str());
        let key_b = (b.split('.').count(), b.len(), b.as_str());
        key_a.cmp(&key_b)
    })
}

#[derive(Debug, Clone, Default)]
struct XcodegenTarget {
    name: String,
    target_type: Option<String>,
    platforms: Vec<String>,
    deployment_target_scalar: Option<String>,
    deployment_target_map: BTreeMap<String, String>,
    bundle_ids: Vec<String>,
    product_name: Option<String>,
}

impl XcodegenTarget {
    fn is_app_target(&self) -> bool {
        if self.name.ends_with("Tests") || self.name.ends_with("UITests") {
            return false;
        }
        match self.target_type.as_deref() {
            Some(t) => t.eq_ignore_ascii_case("application"),
            None => true,
        }
    }

    fn min_runtime_for(&self, platform: &str) -> Option<String> {
        self.deployment_target_map
            .get(platform)
            .cloned()
            .or_else(|| self.deployment_target_scalar.clone())
    }
}

#[derive(Debug, Clone, Default)]
struct XcodegenMeta {
    spec_path: PathBuf,
    name: Option<String>,
    team_id: Option<String>,
    bundle_id_prefix: Option<String>,
    fallback_bundle_ids: Vec<String>,
    targets: Vec<XcodegenTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum YamlSubMode {
    None,
    PlatformList { indent: usize },
    DeploymentMap { indent: usize },
}

fn push_xcodegen_platforms(target: &mut XcodegenTarget, raw: &str) {
    let cleaned = raw.trim().trim_start_matches('[').trim_end_matches(']');
    for token in cleaned.split([',', ' ']) {
        let token = token.trim().trim_matches(|c| c == '"' || c == '\'');
        if token.is_empty() {
            continue;
        }
        if let Ok(norm) = normalize_init_platform(token) {
            if !target.platforms.iter().any(|p| p == norm) {
                target.platforms.push(norm.to_string());
            }
        }
    }
}

fn parse_xcodegen_spec(spec_path: PathBuf, text: &str) -> XcodegenMeta {
    let mut meta = XcodegenMeta {
        spec_path,
        ..Default::default()
    };
    let mut in_targets = false;
    let mut targets_indent = 0usize;
    let mut target_indent: Option<usize> = None;
    let mut current_target: Option<XcodegenTarget> = None;
    let mut sub_mode = YamlSubMode::None;

    for raw_line in text.lines() {
        let no_comment = strip_yaml_comment(raw_line).trim_end();
        let trimmed = no_comment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = no_comment.len() - no_comment.trim_start_matches(' ').len();

        if in_targets && indent <= targets_indent && trimmed != "targets:" {
            if let Some(t) = current_target.take() {
                meta.targets.push(t);
            }
            in_targets = false;
            target_indent = None;
            sub_mode = YamlSubMode::None;
        }

        if in_targets {
            match sub_mode {
                YamlSubMode::PlatformList { indent: sub_indent }
                    if indent >= sub_indent && trimmed.starts_with("- ") =>
                {
                    if let Some(t) = current_target.as_mut() {
                        let item = trimmed.trim_start_matches('-').trim();
                        push_xcodegen_platforms(t, item);
                    }
                    continue;
                }
                YamlSubMode::DeploymentMap { indent: sub_indent } if indent > sub_indent => {
                    if let Some((plat_key, val)) = trimmed.split_once(':') {
                        if let (Ok(plat), Some(ver)) = (
                            normalize_init_platform(plat_key.trim().trim_matches(['"', '\''])),
                            normalize_min_runtime(val),
                        ) {
                            if let Some(t) = current_target.as_mut() {
                                t.deployment_target_map.insert(plat.to_string(), ver);
                            }
                        }
                    }
                    continue;
                }
                _ => {
                    sub_mode = YamlSubMode::None;
                }
            }

            let is_target_header = !trimmed.starts_with("- ")
                && trimmed.ends_with(':')
                && match target_indent {
                    None => {
                        target_indent = Some(indent);
                        true
                    }
                    Some(ti) => indent == ti,
                };
            if is_target_header {
                if let Some(t) = current_target.take() {
                    meta.targets.push(t);
                }
                let name = trimmed
                    .trim_end_matches(':')
                    .trim()
                    .trim_matches(['"', '\''])
                    .to_string();
                current_target = Some(XcodegenTarget {
                    name,
                    ..Default::default()
                });
                continue;
            }

            if let (Some(t), Some((key, val))) = (current_target.as_mut(), trimmed.split_once(':'))
            {
                let key = key.trim();
                let val = val.trim();
                match key {
                    "type" => t.target_type = clean_setting_value(val),
                    "platform" => {
                        if val.is_empty() {
                            sub_mode = YamlSubMode::PlatformList { indent };
                        } else {
                            push_xcodegen_platforms(t, val);
                        }
                    }
                    "deploymentTarget" => {
                        if val.is_empty() {
                            sub_mode = YamlSubMode::DeploymentMap { indent };
                        } else if let Some(ver) = normalize_min_runtime(val) {
                            t.deployment_target_scalar = Some(ver);
                        }
                    }
                    "PRODUCT_BUNDLE_IDENTIFIER" => {
                        if let Some(v) = clean_setting_value(val) {
                            t.bundle_ids.push(v);
                        }
                    }
                    "PRODUCT_NAME" => {
                        if let Some(v) = clean_setting_value(val) {
                            t.product_name = Some(v);
                        }
                    }
                    "DEVELOPMENT_TEAM" if meta.team_id.is_none() => {
                        meta.team_id = clean_setting_value(val);
                    }
                    _ => {}
                }
            }
            continue;
        }

        if trimmed == "targets:" {
            in_targets = true;
            targets_indent = indent;
            target_indent = None;
            continue;
        }

        if let Some((key, val)) = trimmed.split_once(':') {
            let key = key.trim();
            let val = val.trim();
            if indent == 0 && key == "name" {
                meta.name = clean_setting_value(val);
            } else if key == "bundleIdPrefix" && meta.bundle_id_prefix.is_none() {
                meta.bundle_id_prefix = clean_setting_value(val);
            } else if key == "DEVELOPMENT_TEAM" && meta.team_id.is_none() {
                meta.team_id = clean_setting_value(val);
            } else if key == "PRODUCT_BUNDLE_IDENTIFIER" {
                if let Some(v) = clean_setting_value(val) {
                    meta.fallback_bundle_ids.push(v);
                }
            }
        }
    }

    if let Some(t) = current_target.take() {
        meta.targets.push(t);
    }
    meta
}

#[derive(Debug, Clone, Default)]
struct PbxprojMeta {
    bundle_ids: Vec<String>,
    team_id: Option<String>,
    explicit_platforms: BTreeSet<String>,
    fallback_platforms: BTreeSet<String>,
    min_runtimes: BTreeMap<String, String>,
}

fn map_pbx_platform_token(token: &str) -> Option<&'static str> {
    let lower = token.trim().to_ascii_lowercase();
    if lower.starts_with("macosx") {
        Some("mac")
    } else if lower.starts_with("iphoneos") || lower.starts_with("iphonesimulator") {
        Some("ios")
    } else if lower.starts_with("appletvos") || lower.starts_with("appletvsimulator") {
        Some("tv")
    } else if lower.starts_with("watchos") || lower.starts_with("watchsimulator") {
        Some("watch")
    } else {
        None
    }
}

fn parse_pbxproj(text: &str) -> PbxprojMeta {
    let mut meta = PbxprojMeta::default();
    let re = Regex::new(
        r#"\b(PRODUCT_BUNDLE_IDENTIFIER|DEVELOPMENT_TEAM|SUPPORTED_PLATFORMS|SDKROOT|IPHONEOS_DEPLOYMENT_TARGET|TVOS_DEPLOYMENT_TARGET|WATCHOS_DEPLOYMENT_TARGET|MACOSX_DEPLOYMENT_TARGET)\s*=\s*"?([^";\r\n]+)"?\s*;"#,
    )
    .expect("valid pbxproj regex");

    for caps in re.captures_iter(text) {
        let key = &caps[1];
        let Some(val) = clean_setting_value(&caps[2]) else {
            continue;
        };
        match key {
            "PRODUCT_BUNDLE_IDENTIFIER" => meta.bundle_ids.push(val),
            "DEVELOPMENT_TEAM" if meta.team_id.is_none() => meta.team_id = Some(val),
            "SUPPORTED_PLATFORMS" => {
                for tok in val.split_whitespace() {
                    if let Some(plat) = map_pbx_platform_token(tok) {
                        meta.explicit_platforms.insert(plat.to_string());
                    }
                }
            }
            "SDKROOT" if !val.eq_ignore_ascii_case("auto") => {
                if let Some(plat) = map_pbx_platform_token(&val) {
                    meta.explicit_platforms.insert(plat.to_string());
                }
            }
            "IPHONEOS_DEPLOYMENT_TARGET" => {
                meta.fallback_platforms.insert("ios".to_string());
                if !meta.min_runtimes.contains_key("ios") {
                    if let Some(ver) = normalize_min_runtime(&val) {
                        meta.min_runtimes.insert("ios".to_string(), ver);
                    }
                }
            }
            "TVOS_DEPLOYMENT_TARGET" => {
                meta.fallback_platforms.insert("tv".to_string());
                if !meta.min_runtimes.contains_key("tv") {
                    if let Some(ver) = normalize_min_runtime(&val) {
                        meta.min_runtimes.insert("tv".to_string(), ver);
                    }
                }
            }
            "WATCHOS_DEPLOYMENT_TARGET" => {
                meta.fallback_platforms.insert("watch".to_string());
                if !meta.min_runtimes.contains_key("watch") {
                    if let Some(ver) = normalize_min_runtime(&val) {
                        meta.min_runtimes.insert("watch".to_string(), ver);
                    }
                }
            }
            "MACOSX_DEPLOYMENT_TARGET" => {
                meta.fallback_platforms.insert("mac".to_string());
            }
            _ => {}
        }
    }
    meta
}

fn sorted_dir_entries(dir: &Path) -> Result<Vec<(String, PathBuf, bool)>, InitError> {
    let rd = fs::read_dir(dir).map_err(|source| InitError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut entries = Vec::new();
    for item in rd {
        let entry = item.map_err(|source| InitError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
        entries.push((name, path, is_dir));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

fn discover_xcodegen(repo_dir: &Path) -> Result<Option<PathBuf>, InitError> {
    if repo_dir.join("project.yml").is_file() {
        return Ok(Some(PathBuf::from("project.yml")));
    }
    for (name, path, is_dir) in sorted_dir_entries(repo_dir)? {
        if is_dir && !is_ignored_dir(&name) && path.join("project.yml").is_file() {
            return Ok(Some(Path::new(&name).join("project.yml")));
        }
    }
    Ok(None)
}

fn discover_xcodeproj(repo_dir: &Path) -> Result<Option<PathBuf>, InitError> {
    let root_entries = sorted_dir_entries(repo_dir)?;
    for (name, _, is_dir) in &root_entries {
        if *is_dir && !name.starts_with('.') && name.ends_with(".xcodeproj") {
            return Ok(Some(PathBuf::from(name)));
        }
    }
    for (name, path, is_dir) in root_entries {
        if is_dir && !is_ignored_dir(&name) && !name.ends_with(".xcodeproj") {
            for (sub_name, _, sub_is_dir) in sorted_dir_entries(&path)? {
                if sub_is_dir && !sub_name.starts_with('.') && sub_name.ends_with(".xcodeproj") {
                    return Ok(Some(Path::new(&name).join(sub_name)));
                }
            }
        }
    }
    Ok(None)
}

fn discover_shared_schemes(xcodeproj_abs: &Path) -> Vec<String> {
    let schemes_dir = xcodeproj_abs.join("xcshareddata/xcschemes");
    let Ok(entries) = sorted_dir_entries(&schemes_dir) else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter(|(name, path, is_dir)| !is_dir && name.ends_with(".xcscheme") && path.is_file())
        .filter_map(|(name, _, _)| {
            let stem = name.strip_suffix(".xcscheme")?.to_string();
            if stem.is_empty() || stem.ends_with("Tests") || stem.ends_with("UITests") {
                None
            } else {
                Some(stem)
            }
        })
        .collect()
}

fn walk_xcstrings(
    base: &Path,
    rel_prefix: &Path,
    depth: usize,
    out: &mut Vec<PathBuf>,
) -> Result<(), InitError> {
    if depth >= 4 {
        return Ok(());
    }
    for (name, path, is_dir) in sorted_dir_entries(base)? {
        if is_dir {
            if is_ignored_dir(&name)
                || name.ends_with(".xcodeproj")
                || name.ends_with(".xcassets")
                || name.ends_with(".xcworkspace")
            {
                continue;
            }
            let next_rel = rel_prefix.join(&name);
            walk_xcstrings(&path, &next_rel, depth + 1, out)?;
        } else if name.ends_with(".xcstrings") {
            out.push(rel_prefix.join(&name));
        }
    }
    Ok(())
}

fn discover_string_catalog(repo_dir: &Path) -> Result<Option<PathBuf>, InitError> {
    let mut found = Vec::new();
    walk_xcstrings(repo_dir, Path::new(""), 0, &mut found)?;
    let localizable = found
        .iter()
        .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("Localizable.xcstrings"))
        .min_by(|a, b| {
            let ka = (
                a.components().count(),
                a.to_string_lossy().len(),
                a.as_os_str(),
            );
            let kb = (
                b.components().count(),
                b.to_string_lossy().len(),
                b.as_os_str(),
            );
            ka.cmp(&kb)
        })
        .cloned();
    if localizable.is_some() {
        return Ok(localizable);
    }
    if found.len() == 1 {
        Ok(found.into_iter().next())
    } else {
        Ok(None)
    }
}

fn discover_store_doc(repo_dir: &Path, filename: &str) -> Option<PathBuf> {
    for dir in ["Docs", "docs", ""] {
        let rel = if dir.is_empty() {
            PathBuf::from(filename)
        } else {
            Path::new(dir).join(filename)
        };
        if repo_dir.join(&rel).is_file() {
            return Some(rel);
        }
    }
    None
}

fn pick_shared_scheme(schemes: &[String], app_name: &str, platform: &str) -> Option<String> {
    if schemes.is_empty() {
        return None;
    }
    let suffix = match platform {
        "mac" => "Mac",
        "ios" => "iOS",
        "tv" => "TV",
        "watch" => "Watch",
        _ => "",
    };
    let preferred_plat = format!("{app_name}{suffix}");
    if let Some(found) = schemes
        .iter()
        .find(|s| s.eq_ignore_ascii_case(&preferred_plat))
    {
        return Some(found.clone());
    }
    if let Some(found) = schemes.iter().find(|s| s.eq_ignore_ascii_case(app_name)) {
        return Some(found.clone());
    }
    schemes.first().cloned()
}

pub fn detect_project(opts: &InitOptions) -> Result<DetectedProject, InitError> {
    if !opts.repo_dir.is_dir() {
        return Err(InitError::InvalidDirectory(opts.repo_dir.clone()));
    }

    let mut requested_platforms = Vec::new();
    for raw in &opts.platforms {
        let norm = normalize_init_platform(raw)?;
        requested_platforms.push(norm.to_string());
    }
    let cli_platforms = order_platforms(requested_platforms);

    let xcodegen_spec = discover_xcodegen(&opts.repo_dir)?;
    let xcodegen_meta = match &xcodegen_spec {
        Some(rel) => {
            let abs = opts.repo_dir.join(rel);
            let text =
                fs::read_to_string(&abs).map_err(|source| InitError::Io { path: abs, source })?;
            Some(parse_xcodegen_spec(rel.clone(), &text))
        }
        None => None,
    };

    let existing_xcodeproj = discover_xcodeproj(&opts.repo_dir)?;

    let app_name = opts
        .project
        .as_deref()
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            opts.scheme
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| xcodegen_meta.as_ref().and_then(|m| m.name.clone()))
        .or_else(|| {
            existing_xcodeproj
                .as_deref()
                .and_then(|p| p.file_stem())
                .and_then(|s| s.to_str())
                .map(str::to_string)
        })
        .or_else(|| {
            let canon = fs::canonicalize(&opts.repo_dir).unwrap_or_else(|_| opts.repo_dir.clone());
            canon
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "MyApp".to_string());

    let (project, project_exists) = if let Some(explicit) = &opts.project {
        let resolved = if explicit.is_absolute() {
            explicit.clone()
        } else {
            opts.repo_dir.join(explicit)
        };
        let stored = if explicit.is_absolute() {
            explicit.clone()
        } else {
            PathBuf::from(format_toml_path(explicit))
        };
        (stored, resolved.exists())
    } else if let Some(detected) = existing_xcodeproj {
        (detected, true)
    } else if let Some(spec) = &xcodegen_spec {
        let parent = spec.parent().unwrap_or_else(|| Path::new(""));
        let proj = parent.join(format!("{app_name}.xcodeproj"));
        let exists = opts.repo_dir.join(&proj).exists();
        (proj, exists)
    } else {
        (PathBuf::from(format!("{app_name}.xcodeproj")), false)
    };

    let xcodeproj_abs = if project.is_absolute() {
        project.clone()
    } else {
        opts.repo_dir.join(&project)
    };
    let pbxproj_path = xcodeproj_abs.join("project.pbxproj");
    let pbx_meta = if pbxproj_path.is_file() {
        let text = fs::read_to_string(&pbxproj_path).map_err(|source| InitError::Io {
            path: pbxproj_path,
            source,
        })?;
        Some(parse_pbxproj(&text))
    } else {
        None
    };
    let shared_schemes = if xcodeproj_abs.is_dir() {
        discover_shared_schemes(&xcodeproj_abs)
    } else {
        Vec::new()
    };

    let (team_id, team_id_is_placeholder) = if let Some(explicit) = opts
        .team_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        (explicit.to_string(), false)
    } else if let Some(t) = pbx_meta.as_ref().and_then(|m| m.team_id.clone()) {
        (t, false)
    } else if let Some(t) = xcodegen_meta.as_ref().and_then(|m| m.team_id.clone()) {
        (t, false)
    } else {
        ("YOUR_TEAM_ID".to_string(), true)
    };

    let xcodegen_app_bundle_ids: Vec<String> = xcodegen_meta
        .as_ref()
        .map(|m| {
            m.targets
                .iter()
                .filter(|t| t.is_app_target())
                .flat_map(|t| t.bundle_ids.iter().cloned())
                .collect()
        })
        .unwrap_or_default();
    let mut fallback_bundle_ids = Vec::new();
    if let Some(pbx) = &pbx_meta {
        fallback_bundle_ids.extend(pbx.bundle_ids.iter().cloned());
    }
    if let Some(xg) = &xcodegen_meta {
        fallback_bundle_ids.extend(xg.fallback_bundle_ids.iter().cloned());
    }

    let (bundle_id, bundle_id_is_placeholder) = if let Some(explicit) = opts
        .bundle_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        (explicit.to_string(), false)
    } else if let Some(id) = pick_primary_bundle_id(&xcodegen_app_bundle_ids) {
        (id, false)
    } else if let Some(id) = pick_primary_bundle_id(&fallback_bundle_ids) {
        (id, false)
    } else if let Some(prefix) = xcodegen_meta
        .as_ref()
        .and_then(|m| m.bundle_id_prefix.as_deref())
    {
        (
            format!(
                "{}.{}",
                prefix.trim_end_matches('.'),
                sanitize_bundle_segment(&app_name)
            ),
            false,
        )
    } else {
        (
            format!("com.example.{}", sanitize_bundle_segment(&app_name)),
            true,
        )
    };

    let platform_names = if !cli_platforms.is_empty() {
        cli_platforms
    } else {
        let mut detected_plats = Vec::new();
        if let Some(xg) = &xcodegen_meta {
            for target in xg.targets.iter().filter(|t| t.is_app_target()) {
                detected_plats.extend(target.platforms.iter().cloned());
            }
        }
        if let Some(pbx) = &pbx_meta {
            if !pbx.explicit_platforms.is_empty() {
                detected_plats.extend(pbx.explicit_platforms.iter().cloned());
            } else {
                detected_plats.extend(pbx.fallback_platforms.iter().cloned());
            }
        }
        let ordered = order_platforms(detected_plats);
        if ordered.is_empty() {
            vec!["mac".to_string(), "ios".to_string()]
        } else {
            ordered
        }
    };

    let cli_scheme = opts
        .scheme
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let platforms = platform_names
        .into_iter()
        .map(|plat| {
            let matching_xg = xcodegen_meta.as_ref().and_then(|xg| {
                xg.targets
                    .iter()
                    .find(|t| t.is_app_target() && t.platforms.iter().any(|p| p == &plat))
            });
            let scheme = if let Some(s) = cli_scheme {
                s.to_string()
            } else if let Some(target) = matching_xg {
                target.name.clone()
            } else if let Some(shared) = pick_shared_scheme(&shared_schemes, &app_name, &plat) {
                shared
            } else {
                app_name.clone()
            };

            let product_name = if cli_scheme.is_none() {
                matching_xg
                    .and_then(|t| t.product_name.as_ref())
                    .filter(|pn| *pn != &scheme)
                    .cloned()
            } else {
                None
            };

            let min_runtime = if matches!(plat.as_str(), "ios" | "tv" | "watch") {
                matching_xg
                    .and_then(|t| t.min_runtime_for(&plat))
                    .or_else(|| {
                        pbx_meta
                            .as_ref()
                            .and_then(|pbx| pbx.min_runtimes.get(&plat).cloned())
                    })
            } else {
                None
            };

            DetectedPlatform {
                name: plat,
                scheme,
                min_runtime,
                product_name,
            }
        })
        .collect();

    let test_timeout = opts.test_timeout.unwrap_or(DEFAULT_TEST_TIMEOUT_SECS);
    let string_catalog = discover_string_catalog(&opts.repo_dir)?;
    let store_listing = discover_store_doc(&opts.repo_dir, "STORE-LISTING.md");
    let store_submission = discover_store_doc(&opts.repo_dir, "SUBMISSION.md");

    Ok(DetectedProject {
        app_name,
        bundle_id,
        bundle_id_is_placeholder,
        team_id,
        team_id_is_placeholder,
        asc_app_id: opts
            .asc_app_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        project,
        project_exists,
        xcodegen_spec: xcodegen_meta.map(|m| m.spec_path),
        platforms,
        test_timeout,
        string_catalog,
        store_listing,
        store_submission,
    })
}

pub fn render_fusspot_toml(detected: &DetectedProject) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "[app]");
    let _ = writeln!(out, "bundle_id = {}", toml_quote(&detected.bundle_id));
    let _ = writeln!(out, "team_id = {}", toml_quote(&detected.team_id));
    if let Some(asc_id) = &detected.asc_app_id {
        let _ = writeln!(out, "asc_app_id = {}", toml_quote(asc_id));
    } else {
        let _ = writeln!(out, "# asc_app_id = \"1234567890\"");
    }
    let _ = writeln!(
        out,
        "project = {}",
        toml_quote(&format_toml_path(&detected.project))
    );
    if let Some(spec) = &detected.xcodegen_spec {
        let spec_str = format_toml_path(spec);
        let _ = writeln!(
            out,
            "version_source = {{ xcodegen = {} }}",
            toml_quote(&spec_str)
        );
        let pre_cmd = format!("xcodegen generate --spec {spec_str}");
        let _ = writeln!(out, "pre_build = [{}]", toml_quote(&pre_cmd));
    }
    let flags: Vec<String> = DEFAULT_ARCHIVE_FLAGS
        .iter()
        .map(|f| toml_quote(f))
        .collect();
    let _ = writeln!(out, "archive_flags = [{}]", flags.join(", "));

    for plat in &detected.platforms {
        let _ = writeln!(out);
        let _ = writeln!(out, "[platforms.{}]", plat.name);
        let _ = writeln!(out, "scheme = {}", toml_quote(&plat.scheme));
        if let Some(pn) = &plat.product_name {
            let _ = writeln!(out, "product_name = {}", toml_quote(pn));
        }
        if let Some(min_rt) = &plat.min_runtime {
            let _ = writeln!(out, "min_runtime = {}", toml_quote(min_rt));
        }
        if plat.name == "mac" {
            let _ = writeln!(out, "verify_sandbox = true");
            let _ = writeln!(out, "verify_hardened_runtime = true");
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "[run]");
    let _ = writeln!(out, "derived_data = \".context/DerivedData\"");
    let _ = writeln!(out, "test_timeout = {}", detected.test_timeout);

    let _ = writeln!(out);
    if let Some(cat) = &detected.string_catalog {
        let _ = writeln!(out, "[checks]");
        let _ = writeln!(
            out,
            "string_catalog = {}",
            toml_quote(&format_toml_path(cat))
        );
        let _ = writeln!(out, "# review_prompt = true");
        let _ = writeln!(out, "# redeem_code = true");
    } else {
        let _ = writeln!(out, "# [checks]");
        let _ = writeln!(
            out,
            "# string_catalog = \"Resources/Localizable.xcstrings\""
        );
        let _ = writeln!(out, "# review_prompt = true");
        let _ = writeln!(out, "# redeem_code = true");
    }

    let store_plats: Vec<String> = detected
        .platforms
        .iter()
        .map(|p| p.name.as_str())
        .filter(|name| STORE_PLATFORMS.contains(name))
        .map(toml_quote)
        .collect();

    let _ = writeln!(out);
    if detected.store_listing.is_some() || detected.store_submission.is_some() {
        let _ = writeln!(out, "[store]");
        if let Some(listing) = &detected.store_listing {
            let _ = writeln!(out, "listing = {}", toml_quote(&format_toml_path(listing)));
        }
        if let Some(sub) = &detected.store_submission {
            let _ = writeln!(out, "submission = {}", toml_quote(&format_toml_path(sub)));
        }
        if !store_plats.is_empty() {
            let _ = writeln!(out, "platforms = [{}]", store_plats.join(", "));
        }
    } else {
        let _ = writeln!(out, "# [store]");
        let _ = writeln!(out, "# listing = \"Docs/STORE-LISTING.md\"");
        let _ = writeln!(out, "# submission = \"Docs/SUBMISSION.md\"");
        let comment_plats = if store_plats.is_empty() {
            "[\"mac\", \"ios\"]".to_string()
        } else {
            format!("[{}]", store_plats.join(", "))
        };
        let _ = writeln!(out, "# platforms = {comment_plats}");
    }

    out
}

pub fn init_repo(opts: &InitOptions) -> Result<InitResult, InitError> {
    if !opts.repo_dir.is_dir() {
        return Err(InitError::InvalidDirectory(opts.repo_dir.clone()));
    }

    let existed = opts.output_path.exists();
    if existed && !opts.force && !opts.dry_run {
        return Err(InitError::AlreadyExists(opts.output_path.clone()));
    }

    let detected = detect_project(opts)?;
    let rendered = render_fusspot_toml(&detected);

    toml::from_str::<FusspotConfig>(&rendered)
        .map_err(|e| InitError::InvalidGeneratedConfig(e.to_string()))?;

    if !opts.dry_run {
        if let Some(parent) = opts.output_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| InitError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
        }
        fs::write(&opts.output_path, &rendered).map_err(|source| InitError::Io {
            path: opts.output_path.clone(),
            source,
        })?;
    }

    Ok(InitResult {
        output_path: opts.output_path.clone(),
        overwrote: existed,
        dry_run: opts.dry_run,
        rendered,
        detected,
    })
}
