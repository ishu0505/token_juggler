//! Caller authentication binding gateway requests to `(project, environment, profile, task_id, job_id)`.
//!
//! Upstream provider API keys never leave the gateway process; callers authenticate to
//! the gateway with a gateway bearer key (or `x-api-key` / `x-goog-api-key`) mapped to
//! a project, environment, and inference profile.

use std::collections::HashMap;

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

/// Authenticated caller identity attached to a single gateway request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallerIdentity {
    pub project: Option<String>,
    pub environment: Option<String>,
    pub profile: Option<String>,
    pub task_id: Option<String>,
    pub job_id: Option<String>,
}

/// Static key mapping entry parsed from `TOKENJUGGLER_GATEWAY_KEYS_JSON`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct KeyPolicy {
    pub project: Option<String>,
    pub environment: Option<String>,
    pub profile: Option<String>,
}

/// Gateway key verifier. When `keys` is empty, runs in open/dev mode and honors
/// optional `X-TokenJuggler-Project` / `X-TokenJuggler-Env` headers.
#[derive(Debug, Clone, Default)]
pub struct AuthStore {
    keys: HashMap<String, KeyPolicy>,
    default_project: Option<String>,
}

impl AuthStore {
    /// Open/dev mode authenticator (no caller keys required).
    pub fn open(default_project: Option<String>) -> Self {
        Self {
            keys: HashMap::new(),
            default_project,
        }
    }

    /// Build from a JSON object mapping `"<secret-token>" -> {"project": "...", "environment": "..."}`.
    pub fn from_json(raw: &str, default_project: Option<String>) -> Result<Self, String> {
        let keys: HashMap<String, KeyPolicy> =
            serde_json::from_str(raw).map_err(|e| format!("invalid gateway keys JSON: {e}"))?;
        Ok(Self {
            keys,
            default_project,
        })
    }

    /// Whether authentication is enforced.
    pub fn is_enforced(&self) -> bool {
        !self.keys.is_empty()
    }

    /// Authenticate request headers and extract `CallerIdentity`.
    pub fn authenticate(&self, headers: &HeaderMap) -> Result<CallerIdentity, &'static str> {
        let task_id = header_str(headers, "x-tokenjuggler-task-id");
        let job_id = header_str(headers, "x-tokenjuggler-job-id");

        if self.keys.is_empty() {
            return Ok(CallerIdentity {
                project: header_str(headers, "x-tokenjuggler-project")
                    .or_else(|| self.default_project.clone()),
                environment: header_str(headers, "x-tokenjuggler-env"),
                profile: header_str(headers, "x-tokenjuggler-profile"),
                task_id,
                job_id,
            });
        }

        let token = extract_caller_token(headers).ok_or("missing gateway API key")?;
        let policy = self.keys.get(token).ok_or("invalid gateway API key")?;
        Ok(CallerIdentity {
            project: policy.project.clone().or_else(|| self.default_project.clone()),
            environment: policy.environment.clone(),
            profile: policy.profile.clone(),
            task_id,
            job_id,
        })
    }
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_caller_token(headers: &HeaderMap) -> Option<&str> {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok())
        && let Some(rest) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
    {
        let trimmed = rest.trim();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    for name in ["x-api-key", "x-goog-api-key"] {
        if let Some(val) = headers.get(name).and_then(|v| v.to_str().ok()) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn enforced_auth_maps_token_to_project_and_env() {
        let store = AuthStore::from_json(
            r#"{"gw-secret-1": {"project": "alpha", "environment": "prod", "profile": "approved"}}"#,
            None,
        )
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("authorization", HeaderValue::from_static("Bearer gw-secret-1"));
        headers.insert("x-tokenjuggler-task-id", HeaderValue::from_static("ocr"));
        headers.insert("x-tokenjuggler-job-id", HeaderValue::from_static("job-9"));

        headers.insert("x-tokenjuggler-profile", HeaderValue::from_static("spoofed"));
        let id = store.authenticate(&headers).unwrap();
        assert_eq!(id.profile.as_deref(), Some("approved"));
        assert_eq!(id.project.as_deref(), Some("alpha"));
        assert_eq!(id.environment.as_deref(), Some("prod"));
        assert_eq!(id.task_id.as_deref(), Some("ocr"));
        assert_eq!(id.job_id.as_deref(), Some("job-9"));
    }

    #[test]
    fn enforced_auth_rejects_unknown_token() {
        let store = AuthStore::from_json(r#"{"gw-secret-1": {"project": "alpha"}}"#, None).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", HeaderValue::from_static("wrong"));
        assert!(store.authenticate(&headers).is_err());
    }
}
