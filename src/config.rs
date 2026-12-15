use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::Deserialize;
use thiserror::Error;

pub const CONFIG_FILENAME: &str = "fusspot.toml";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("configuration file not found: {0}")]
    NotFound(PathBuf),
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("no [app] section in {0}; add [app] or pass explicit flags")]
    MissingApp(PathBuf),
    #[error("no MARKETING_VERSION found in {0}")]
    MissingMarketingVersion(PathBuf),
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FusspotConfig {
    pub app: Option<AppConfig>,
    #[serde(default)]
    pub platforms: BTreeMap<String, PlatformConfig>,
    #[serde(default)]
    pub checks: ChecksConfig,
    #[serde(default)]
    pub store: StoreConfig,
    #[serde(default)]
    pub run: RunConfig,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    pub bundle_id: String,
    pub team_id: String,
    pub asc_app_id: Option<String>,
    pub project: PathBuf,
    pub version_source: Option<VersionSource>,
    #[serde(default)]
    pub pre_build: Vec<String>,
    #[serde(default)]
    pub archive_flags: Vec<String>,
    #[serde(default = "default_derived_data")]
    pub derived_data: PathBuf,
    #[serde(default = "default_release_output")]
    pub release_output: PathBuf,
    #[serde(default = "default_beta_group")]
    pub beta_group: String,
}

fn default_derived_data() -> PathBuf {
    PathBuf::from("build/DerivedData")
}

fn default_release_output() -> PathBuf {
    PathBuf::from("build/release")
}

fn default_beta_group() -> String {
    "Public Beta".to_string()
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VersionSource {
    Pbxproj(PathBuf),
    Xcodegen(PathBuf),
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlatformConfig {
    pub scheme: Option<String>,
    pub product_name: Option<String>,
    pub destination: Option<String>,
    pub min_runtime: Option<String>,
    pub preferred_simulator: Option<String>,
    #[serde(default = "default_true")]
    pub default: bool,
    pub disabled_reason: Option<String>,
    #[serde(default)]
    pub required_extensions: Vec<String>,
    pub verify_codesign: Option<bool>,
    pub verify_sandbox: Option<bool>,
    pub verify_hardened_runtime: Option<bool>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MacLaunchMode {
    #[default]
    Exec,
    Open,
}

pub const DEFAULT_TEST_TIMEOUT_SECS: u64 = 600;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RunConfig {
    #[serde(default = "default_run_derived_data")]
    pub derived_data: PathBuf,
    #[serde(default = "default_run_configuration")]
    pub configuration: String,
    pub build_flags: Option<Vec<String>>,
    #[serde(default)]
    pub simulators: BTreeMap<String, String>,
    #[serde(default)]
    pub mac_launch: MacLaunchMode,
    #[serde(default = "default_run_test_timeout")]
    pub test_timeout: u64,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            derived_data: default_run_derived_data(),
            configuration: default_run_configuration(),
            build_flags: None,
            simulators: BTreeMap::new(),
            mac_launch: MacLaunchMode::Exec,
            test_timeout: default_run_test_timeout(),
        }
    }
}

impl RunConfig {
    pub fn effective_build_flags(&self, app: &AppConfig) -> Vec<String> {
        match &self.build_flags {
            Some(flags) => flags.clone(),
            None => app
                .archive_flags
                .iter()
                .filter(|f| f.as_str() != "-onlyUsePackageVersionsFromResolvedFile")
                .cloned()
                .collect(),
        }
    }
}

fn default_run_derived_data() -> PathBuf {
    PathBuf::from(".context/DerivedData")
}

fn default_run_configuration() -> String {
    "Debug".to_string()
}

fn default_run_test_timeout() -> u64 {
    DEFAULT_TEST_TIMEOUT_SECS
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChecksConfig {
    pub string_catalog: Option<PathBuf>,
    pub pbxproj: Option<PathBuf>,
    #[serde(default = "default_true")]
    pub review_prompt: bool,
    #[serde(default = "default_true")]
    pub redeem_code: bool,
    #[serde(default)]
    pub app_source_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub review_prompt_patterns: Vec<String>,
    #[serde(default)]
    pub redeem_code_patterns: Vec<String>,
}

impl Default for ChecksConfig {
    fn default() -> Self {
        Self {
            string_catalog: None,
            pbxproj: None,
            review_prompt: true,
            redeem_code: true,
            app_source_dirs: Vec::new(),
            review_prompt_patterns: Vec::new(),
            redeem_code_patterns: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StoreConfig {
    pub listing: Option<PathBuf>,
    pub submission: Option<PathBuf>,
    #[serde(default)]
    pub platforms: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub path: PathBuf,
    pub repo_root: PathBuf,
    pub config: FusspotConfig,
}

impl LoadedConfig {
    pub fn require_app(&self) -> Result<&AppConfig, ConfigError> {
        self.config
            .app
            .as_ref()
            .ok_or_else(|| ConfigError::MissingApp(self.path.clone()))
    }

    pub fn resolve_path(&self, rel_or_abs: &Path) -> PathBuf {
        if rel_or_abs.is_absolute() {
            rel_or_abs.to_path_buf()
        } else {
            self.repo_root.join(rel_or_abs)
        }
    }
}

pub fn load_config(path: &Path) -> Result<LoadedConfig, ConfigError> {
    if !path.is_file() {
        return Err(ConfigError::NotFound(path.to_path_buf()));
    }
    let abs_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = fs::read_to_string(&abs_path).map_err(|source| ConfigError::Io {
        path: abs_path.clone(),
        source,
    })?;
    let config: FusspotConfig = toml::from_str(&text).map_err(|source| ConfigError::Parse {
        path: abs_path.clone(),
        source,
    })?;
    let repo_root = abs_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(LoadedConfig {
        path: abs_path,
        repo_root,
        config,
    })
}

pub fn discover_config_from(start_dir: &Path) -> Result<Option<LoadedConfig>, ConfigError> {
    let abs_start = if start_dir.is_absolute() {
        start_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| ConfigError::Io {
                path: PathBuf::from("."),
                source,
            })?
            .join(start_dir)
    };
    if !abs_start.is_dir() {
        return Ok(None);
    }
    let abs_start = fs::canonicalize(&abs_start).unwrap_or(abs_start);
    for dir in abs_start.ancestors() {
        let candidate = dir.join(CONFIG_FILENAME);
        if candidate.is_file() {
            return load_config(&candidate).map(Some);
        }
    }
    Ok(None)
}

pub fn discover_config(explicit: Option<&Path>) -> Result<Option<LoadedConfig>, ConfigError> {
    if let Some(path) = explicit {
        return load_config(path).map(Some);
    }
    let cwd = std::env::current_dir().map_err(|source| ConfigError::Io {
        path: PathBuf::from("."),
        source,
    })?;
    discover_config_from(&cwd)
}

pub fn read_marketing_version(repo_root: &Path, app: &AppConfig) -> Result<String, ConfigError> {
    let (source_path, is_xcodegen) = match &app.version_source {
        Some(VersionSource::Pbxproj(rel)) => (resolve_from(repo_root, rel), false),
        Some(VersionSource::Xcodegen(rel)) => (resolve_from(repo_root, rel), true),
        None => (
            resolve_from(repo_root, &app.project).join("project.pbxproj"),
            false,
        ),
    };
    let text = fs::read_to_string(&source_path).map_err(|source| ConfigError::Io {
        path: source_path.clone(),
        source,
    })?;
    parse_marketing_version_text(&text, is_xcodegen)
        .ok_or(ConfigError::MissingMarketingVersion(source_path))
}

pub fn parse_marketing_version_text(text: &str, is_xcodegen: bool) -> Option<String> {
    let re = if is_xcodegen {
        Regex::new(r#"^\s*MARKETING_VERSION:\s*["']?([^"'\r\n]+?)["']?\s*(?:#.*)?$"#).ok()?
    } else {
        Regex::new(r#"^\s*MARKETING_VERSION\s*=\s*["']?([^"';\r\n]+?)["']?\s*;\s*$"#).ok()?
    };
    for line in text.lines() {
        if let Some(caps) = re.captures(line) {
            let val = caps[1].trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn resolve_from(root: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}
