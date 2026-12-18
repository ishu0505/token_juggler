//! Resolves validated `Config` + environment variables into routable deployments.

use std::collections::{BTreeMap, BTreeSet};

use crate::config::{
    AccountConfig, Capability, Config, Family, Limits, Price, ProjectQuota, Provider, Reservation,
    RoutingConfig, Window, WireApi,
};

/// Resolved upstream provider credentials kept strictly inside the gateway process.
#[derive(Clone, Default)]
pub struct Credentials {
    pub api_key: Option<String>,
    pub bearer_token: Option<String>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Ready-to-route deployment bound to an account and wire API.
#[derive(Debug, Clone)]
pub struct Deployment {
    pub id: String,
    pub model: String,
    pub family: Family,
    pub account: String,
    pub provider: Provider,
    pub api: WireApi,
    pub model_id: String,
    pub base_url: Option<String>,
    pub credentials: Credentials,
    pub limits: Limits,
    pub account_limits: Option<Limits>,
    pub price: Option<Price>,
    pub reservation: Reservation,
    pub window: Window,
    pub capabilities: BTreeSet<Capability>,
    pub max_output_tokens: u64,
    pub weight: u32,
    pub extra_params: serde_json::Map<String, serde_json::Value>,
}

impl Deployment {
    /// Return true when this deployment supports every capability in `required`.
    pub fn supports(&self, required: &BTreeSet<Capability>) -> bool {
        required.is_subset(&self.capabilities)
    }
}

/// Logical model with its enabled, credentialed deployments.
#[derive(Debug, Clone)]
pub struct Model {
    pub name: String,
    pub family: Family,
    pub capabilities: BTreeSet<Capability>,
    pub deployments: Vec<Deployment>,
    pub routing: RoutingConfig,
    pub max_output_tokens: u64,
}

/// In-memory model and deployment catalog built from one `Config` version.
#[derive(Debug, Clone)]
pub struct Registry {
    pub config: Config,
    pub models: BTreeMap<String, Model>,
    pub deployments: BTreeMap<String, Deployment>,
    pub unavailable: BTreeMap<String, String>,
}

impl Registry {
    /// Build a `Registry` resolving credentials from the current process environment.
    pub fn from_env(config: Config) -> Self {
        let env: BTreeMap<String, String> = std::env::vars().collect();
        Self::new(config, &env)
    }

    /// Build a `Registry` resolving credentials from an explicit `env` map.
    pub fn new(config: Config, env: &BTreeMap<String, String>) -> Self {
        let mut registry = Self {
            config,
            models: BTreeMap::new(),
            deployments: BTreeMap::new(),
            unavailable: BTreeMap::new(),
        };
        registry.build(env);
        registry
    }

    /// Resolve a logical model name or upstream `model_id` to a `Model`.
    pub fn resolve_model(&self, name: Option<&str>, default_model: Option<&str>) -> Option<&Model> {
        if let Some(requested) = name {
            if let Some(model) = self.models.get(requested) {
                return Some(model);
            }
            for dep in self.deployments.values() {
                if dep.model_id == requested {
                    return self.models.get(&dep.model);
                }
            }
        }
        let fallback = default_model?;
        self.models.get(fallback)
    }

    /// Return `project`'s effective cap/reserve on `deployment_id`, if configured.
    pub fn project_quota(&self, project: Option<&str>, deployment_id: &str) -> Option<ProjectQuota> {
        let proj_name = project?;
        let proj = self.config.projects.get(proj_name)?;
        Some(proj.quota_for(deployment_id))
    }

    /// Return every project holding a non-zero reserve on `deployment_id`.
    pub fn reservations(&self, deployment_id: &str) -> BTreeMap<String, ProjectQuota> {
        let mut out = BTreeMap::new();
        for (name, proj) in &self.config.projects {
            let quota = proj.quota_for(deployment_id);
            if quota.reserve.unwrap_or(0.0) > 0.0 {
                out.insert(name.clone(), quota);
            }
        }
        out
    }

    fn build(&mut self, env: &BTreeMap<String, String>) {
        let defaults = self.config.defaults.clone();
        for (name, model_cfg) in &self.config.models {
            let mut model_caps: BTreeSet<Capability> =
                model_cfg.capabilities.iter().copied().collect();
            model_caps.insert(Capability::Text);
            let max_out = model_cfg.max_output_tokens.unwrap_or(defaults.max_output_tokens);
            let mut built = Vec::new();

            for dep_cfg in &model_cfg.deployments {
                let dep_id = format!("{name}@{}", dep_cfg.account);
                if !dep_cfg.enabled {
                    self.unavailable
                        .insert(dep_id, "disabled in config".to_string());
                    continue;
                }
                let account = &self.config.accounts[&dep_cfg.account];
                let Some(api) = dep_cfg
                    .api
                    .or_else(|| default_api(account.provider, model_cfg.family))
                else {
                    self.unavailable.insert(
                        dep_id,
                        format!(
                            "{} has no default API for {:?} models; set `api:` on the deployment",
                            account.provider.as_str(),
                            model_cfg.family
                        ),
                    );
                    continue;
                };

                let (credentials, base_url) = match resolve_endpoint(account, api, env) {
                    Ok(pair) => pair,
                    Err(reason) => {
                        self.unavailable.insert(dep_id, reason);
                        continue;
                    }
                };

                let excluded: BTreeSet<Capability> =
                    dep_cfg.exclude_capabilities.iter().copied().collect();
                let capabilities = model_caps.difference(&excluded).copied().collect();
                let dep = Deployment {
                    id: dep_id.clone(),
                    model: name.clone(),
                    family: model_cfg.family,
                    account: dep_cfg.account.clone(),
                    provider: account.provider,
                    api,
                    model_id: dep_cfg.model_id.clone(),
                    base_url,
                    credentials,
                    limits: defaults.limits.merged(dep_cfg.limits.as_ref()),
                    account_limits: account.limits.clone(),
                    price: dep_cfg.price.clone().or_else(|| model_cfg.price.clone()),
                    reservation: dep_cfg.reservation.unwrap_or(defaults.reservation),
                    window: dep_cfg.window.unwrap_or(defaults.window),
                    capabilities,
                    max_output_tokens: max_out,
                    weight: dep_cfg.weight,
                    extra_params: dep_cfg.extra_params.clone(),
                };
                self.deployments.insert(dep_id, dep.clone());
                built.push(dep);
            }

            self.models.insert(
                name.clone(),
                Model {
                    name: name.clone(),
                    family: model_cfg.family,
                    capabilities: model_caps,
                    deployments: built,
                    routing: model_cfg.routing.clone(),
                    max_output_tokens: max_out,
                },
            );
        }
    }
}

fn default_api(provider: Provider, family: Family) -> Option<WireApi> {
    match (provider, family) {
        (Provider::Openai, Family::Gpt) => Some(WireApi::OpenaiResponses),
        (Provider::Databricks, Family::Gpt) => Some(WireApi::OpenaiResponses),
        (Provider::Databricks, Family::Gemini) => Some(WireApi::GenaiGenerateContent),
        (Provider::Databricks, Family::Claude) => Some(WireApi::AnthropicMessages),
        (Provider::Bedrock, Family::Gpt) => Some(WireApi::OpenaiResponses),
        (Provider::GoogleAiStudio, Family::Gemini) => Some(WireApi::GenaiInteractions),
        (Provider::Vertex, Family::Gemini) => Some(WireApi::GenaiGenerateContent),
        (Provider::Anthropic, Family::Claude) => Some(WireApi::AnthropicMessages),
        _ => None,
    }
}

fn databricks_gateway_path(api: WireApi) -> Result<&'static str, String> {
    match api {
        WireApi::OpenaiResponses => Ok("/ai-gateway/openai/v1"),
        WireApi::GenaiGenerateContent => Ok("/ai-gateway/gemini"),
        WireApi::AnthropicMessages => Ok("/ai-gateway/anthropic"),
        WireApi::GenaiInteractions => {
            Err("databricks does not support genai_interactions".to_string())
        }
        // No verified Databricks AI Gateway embeddings path yet: require an explicit URL.
        WireApi::OpenaiEmbeddings => Err(
            "databricks openai_embeddings needs an explicit `base_url` or `base_url_env`".to_string(),
        ),
    }
}

fn env_value(
    var: Option<&str>,
    field_name: &str,
    provider: Provider,
    env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let Some(var_name) = var else {
        return Err(format!("{} account needs `{field_name}` set", provider.as_str()));
    };
    if var_name.starts_with("ssm://") {
        if let Some(raw_map) = env.get("TOKENJUGGLER_SSM_MAP_JSON") {
            let parsed: BTreeMap<String, String> = serde_json::from_str(raw_map)
                .map_err(|e| format!("invalid TOKENJUGGLER_SSM_MAP_JSON: {e}"))?;
            if let Some(val) = parsed.get(var_name).filter(|v| !v.is_empty()) {
                return Ok(val.clone());
            }
        }
        return Err(format!(
            "SSM reference {var_name} requires TOKENJUGGLER_SSM_MAP_JSON or injecting the parameter as an env var"
        ));
    }
    match env.get(var_name) {
        Some(val) if !val.is_empty() => Ok(val.clone()),
        _ => Err(format!("env var {var_name} is not set")),
    }
}

fn resolve_endpoint(
    account: &AccountConfig,
    api: WireApi,
    env: &BTreeMap<String, String>,
) -> Result<(Credentials, Option<String>), String> {
    let credentials = match account.provider {
        Provider::Openai | Provider::GoogleAiStudio | Provider::Anthropic => Credentials {
            api_key: Some(env_value(
                account.api_key_env.as_deref(),
                "api_key_env",
                account.provider,
                env,
            )?),
            bearer_token: None,
        },
        Provider::Databricks => Credentials {
            api_key: None,
            bearer_token: Some(env_value(
                account.token_env.as_deref(),
                "token_env",
                account.provider,
                env,
            )?),
        },
        Provider::Bedrock => {
            return Err("bedrock SigV4 upstream auth is deferred to a follow-up".to_string());
        }
        Provider::Vertex => {
            return Err("vertex OAuth upstream auth is deferred to a follow-up".to_string());
        }
    };

    if let Some(custom) = &account.base_url {
        return Ok((credentials, Some(custom.trim_end_matches('/').to_string())));
    }
    if account.base_url_env.is_some() {
        let resolved = env_value(
            account.base_url_env.as_deref(),
            "base_url_env",
            account.provider,
            env,
        )?;
        return Ok((credentials, Some(resolved.trim_end_matches('/').to_string())));
    }

    let base_url = match account.provider {
        Provider::Openai => Some("https://api.openai.com/v1".to_string()),
        Provider::Databricks => {
            let mut host = env_value(
                account.host_env.as_deref(),
                "host_env",
                account.provider,
                env,
            )?
            .trim_end_matches('/')
            .to_string();
            if !host.starts_with("http") {
                host = format!("https://{host}");
            }
            let suffix = databricks_gateway_path(api)?;
            Some(format!("{host}{suffix}"))
        }
        Provider::GoogleAiStudio | Provider::Anthropic => None,
        Provider::Bedrock | Provider::Vertex => None,
    };
    Ok((credentials, base_url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_config;

    #[test]
    fn resolves_base_url_env_and_ssm_map() {
        let yaml = r#"
namespace: gw-ssm
accounts:
  oa:
    provider: openai
    api_key_env: ssm:///prod/openai-key
    base_url_env: ssm:///prod/openai-url
models:
  gpt-test:
    family: gpt
    deployments:
      - account: oa
        model_id: gpt-4o-mini
        limits: { rpm: 10 }
"#;
        let cfg = parse_config(yaml).expect("valid config");
        let mut env = BTreeMap::new();
        env.insert(
            "TOKENJUGGLER_SSM_MAP_JSON".to_string(),
            r#"{"ssm:///prod/openai-key":"sk-gw","ssm:///prod/openai-url":"https://gw.example/v1/"}"#
                .to_string(),
        );
        let reg = Registry::new(cfg, &env);
        let dep = reg.deployments.get("gpt-test@oa").expect("routable");
        assert_eq!(dep.credentials.api_key.as_deref(), Some("sk-gw"));
        assert_eq!(dep.base_url.as_deref(), Some("https://gw.example/v1"));
    }

    #[test]
    fn rejects_both_base_url_and_base_url_env() {
        let yaml = r#"
namespace: gw-bad
accounts:
  oa:
    provider: openai
    api_key_env: OPENAI_API_KEY
    base_url: https://a.example/v1
    base_url_env: OPENAI_BASE_URL
models:
  gpt-test:
    family: gpt
    deployments:
      - account: oa
        model_id: gpt-4o-mini
        limits: { rpm: 10 }
"#;
        let err = parse_config(yaml).unwrap_err();
        assert!(err.0.contains("not both"), "unexpected err: {}", err.0);
    }
}
