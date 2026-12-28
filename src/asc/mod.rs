use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;
use serde_json::{json, Value};
use thiserror::Error;

pub mod offer_codes;
pub mod release_version;
pub mod submit;
pub mod testflight;

pub const DEFAULT_API_BASE: &str = "https://api.appstoreconnect.apple.com";

#[derive(Debug, Error)]
pub enum AscError {
    #[error(
        "set ASC_KEY_ID and ASC_ISSUER_ID to an App Store Connect API key (Users and Access → Integrations)."
    )]
    MissingCredentials,
    #[error("no API key at {0}. Set ASC_KEY_PATH or move the .p8 there.")]
    MissingKeyFile(PathBuf),
    #[error("failed to read API key {path}: {source}")]
    KeyIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid ES256 private key PEM: {0}")]
    InvalidPrivateKey(String),
    #[error("{method} {path} → {status} {detail}")]
    Api {
        status: u16,
        method: String,
        path: String,
        detail: String,
    },
    #[error("HTTP request failed for {method} {path}: {detail}")]
    Transport {
        method: String,
        path: String,
        detail: String,
    },
    #[error("invalid JSON response from {path}: {detail}")]
    InvalidJson { path: String, detail: String },
    #[error("testflight: {0}")]
    Message(String),
}

#[derive(Debug, Clone)]
pub struct AscCredentials {
    pub key_id: String,
    pub issuer_id: String,
    pub key_path: PathBuf,
    pub private_key_pem: String,
}

impl AscCredentials {
    pub fn from_env() -> Result<Self, AscError> {
        let key_id = std::env::var("ASC_KEY_ID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or(AscError::MissingCredentials)?;
        let issuer_id = std::env::var("ASC_ISSUER_ID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or(AscError::MissingCredentials)?;

        let raw_path = std::env::var("ASC_KEY_PATH")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| format!("~/.appstoreconnect/private_keys/AuthKey_{key_id}.p8"));
        let key_path = expand_tilde(&raw_path);
        if !key_path.exists() {
            return Err(AscError::MissingKeyFile(key_path));
        }
        let private_key_pem = fs::read_to_string(&key_path).map_err(|source| AscError::KeyIo {
            path: key_path.clone(),
            source,
        })?;
        // Validate key upfront so callers fail fast before any Xcode archive runs.
        SigningKey::from_pkcs8_pem(&private_key_pem)
            .map_err(|e| AscError::InvalidPrivateKey(e.to_string()))?;

        Ok(Self {
            key_id,
            issuer_id,
            key_path,
            private_key_pem,
        })
    }
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    } else if raw == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(raw)
}

/// Build an ES256 JWT (IEEE P1363 raw 64-byte `r || s` signature, base64url without padding).
pub fn build_jwt(
    key_id: &str,
    issuer_id: &str,
    private_key_pem: &str,
    now_epoch_secs: u64,
) -> Result<String, AscError> {
    let signing_key = SigningKey::from_pkcs8_pem(private_key_pem)
        .map_err(|e| AscError::InvalidPrivateKey(e.to_string()))?;

    let header = json!({
        "alg": "ES256",
        "kid": key_id,
        "typ": "JWT",
    });
    let payload = json!({
        "iss": issuer_id,
        "iat": now_epoch_secs,
        "exp": now_epoch_secs + 600,
        "aud": "appstoreconnect-v1",
    });

    let header_b64 = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
    let payload_b64 = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
    let signing_input = format!("{header_b64}.{payload_b64}");

    let sig: Signature = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    Ok(format!("{signing_input}.{sig_b64}"))
}

pub trait AscTransport {
    fn call(
        &self,
        method: &str,
        path_or_url: &str,
        body: Option<&Value>,
        params: &[(&str, &str)],
    ) -> Result<Option<Value>, AscError>;
}

pub struct AscClient {
    agent: ureq::Agent,
    base_url: String,
    credentials: AscCredentials,
}

impl AscClient {
    pub fn new(credentials: AscCredentials) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(60))
            .build();
        Self {
            agent,
            base_url: DEFAULT_API_BASE.to_string(),
            credentials,
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    pub fn key_path(&self) -> &Path {
        &self.credentials.key_path
    }

    pub fn key_id(&self) -> &str {
        &self.credentials.key_id
    }

    pub fn issuer_id(&self) -> &str {
        &self.credentials.issuer_id
    }
}

impl AscTransport for AscClient {
    fn call(
        &self,
        method: &str,
        path_or_url: &str,
        body: Option<&Value>,
        params: &[(&str, &str)],
    ) -> Result<Option<Value>, AscError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let token = build_jwt(
            &self.credentials.key_id,
            &self.credentials.issuer_id,
            &self.credentials.private_key_pem,
            now,
        )?;

        let url = if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
            path_or_url.to_string()
        } else {
            format!("{}{}", self.base_url, path_or_url)
        };

        let mut req = self
            .agent
            .request(method, &url)
            .set("Authorization", &format!("Bearer {token}"))
            .set("Content-Type", "application/json");
        for (k, v) in params {
            req = req.query(k, v);
        }

        let response = match body {
            Some(payload) => req.send_json(payload.clone()),
            None => req.call(),
        };

        match response {
            Ok(resp) => {
                let text = resp.into_string().map_err(|e| AscError::Transport {
                    method: method.to_string(),
                    path: path_or_url.to_string(),
                    detail: e.to_string(),
                })?;
                if text.trim().is_empty() {
                    Ok(None)
                } else {
                    let parsed: Value =
                        serde_json::from_str(&text).map_err(|e| AscError::InvalidJson {
                            path: path_or_url.to_string(),
                            detail: e.to_string(),
                        })?;
                    Ok(Some(parsed))
                }
            }
            Err(ureq::Error::Status(status, resp)) => {
                let raw = resp.into_string().unwrap_or_default();
                let detail = parse_asc_error_detail(&raw);
                Err(AscError::Api {
                    status,
                    method: method.to_string(),
                    path: path_or_url.to_string(),
                    detail,
                })
            }
            Err(ureq::Error::Transport(err)) => Err(AscError::Transport {
                method: method.to_string(),
                path: path_or_url.to_string(),
                detail: err.to_string(),
            }),
        }
    }
}

fn parse_asc_error_detail(raw: &str) -> String {
    if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
        if let Some(errors) = parsed.get("errors").and_then(|v| v.as_array()) {
            let parts: Vec<String> = errors
                .iter()
                .map(|e| {
                    let title = e.get("title").and_then(|v| v.as_str()).unwrap_or("");
                    let detail = e.get("detail").and_then(|v| v.as_str()).unwrap_or("");
                    format!("{title}: {detail}")
                })
                .collect();
            if !parts.is_empty() {
                return parts.join("; ");
            }
        }
    }
    raw.to_string()
}

pub fn get_all(
    client: &dyn AscTransport,
    path: &str,
    params: &[(&str, &str)],
) -> Result<Vec<Value>, AscError> {
    let mut items = Vec::new();
    let mut url = Some(path.to_string());
    let mut cur_params: &[(&str, &str)] = params;

    while let Some(next_url) = url {
        let page = client
            .call("GET", &next_url, None, cur_params)?
            .ok_or_else(|| AscError::InvalidJson {
                path: next_url.clone(),
                detail: "empty response body".to_string(),
            })?;
        if let Some(data) = page.get("data").and_then(|d| d.as_array()) {
            items.extend(data.iter().cloned());
        }
        url = page
            .get("links")
            .and_then(|l| l.get("next"))
            .and_then(|n| n.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        cur_params = &[];
    }
    Ok(items)
}
