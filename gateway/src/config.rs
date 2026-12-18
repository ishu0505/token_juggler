//! Validated TokenJuggler YAML configuration models matching `tokenjuggler.settings`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Configuration parsing or validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// Upstream model provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Openai,
    Databricks,
    Bedrock,
    GoogleAiStudio,
    Vertex,
    Anthropic,
}

impl Provider {
    /// Lowercase wire string written to call records.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Databricks => "databricks",
            Self::Bedrock => "bedrock",
            Self::GoogleAiStudio => "google_ai_studio",
            Self::Vertex => "vertex",
            Self::Anthropic => "anthropic",
        }
    }
}

/// Model tokenizer and capability family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    Gpt,
    Gemini,
    Claude,
}

/// Upstream wire protocol spoken by a deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WireApi {
    OpenaiResponses,
    GenaiInteractions,
    GenaiGenerateContent,
    AnthropicMessages,
    /// OpenAI-compatible `POST /v1/embeddings` (gateway only; input tokens, no output).
    OpenaiEmbeddings,
}

impl WireApi {
    /// Canonical config name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenaiResponses => "openai_responses",
            Self::GenaiInteractions => "genai_interactions",
            Self::GenaiGenerateContent => "genai_generate_content",
            Self::AnthropicMessages => "anthropic_messages",
            Self::OpenaiEmbeddings => "openai_embeddings",
        }
    }
}

/// Candidate selection strategy within a model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    #[default]
    Priority,
    RoundRobin,
    Weighted,
    LeastUsed,
}

/// Token bucket burst window policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Window {
    #[default]
    TokenBucket,
    Sliding,
}

/// Pre-call output token reservation mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reservation {
    #[default]
    Strict,
    Estimate,
}

/// Payload feature capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Text,
    Image,
    Pdf,
    Audio,
    Video,
    JsonSchema,
    Reasoning,
}

/// Unit counted by a rate bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitUnit {
    Requests,
    Input,
    Output,
    Total,
}

impl LimitUnit {
    /// Canonical label matching `LIMIT_KINDS` in Python.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requests => "requests",
            Self::Input => "input",
            Self::Output => "output",
            Self::Total => "total",
        }
    }
}

/// Ordered rate limit kinds `(name, window_seconds, unit)` matching Python `LIMIT_KINDS`.
pub const LIMIT_KINDS: [(&str, u64, LimitUnit); 8] = [
    ("rps", 1, LimitUnit::Requests),
    ("rpm", 60, LimitUnit::Requests),
    ("rph", 3_600, LimitUnit::Requests),
    ("rpd", 86_400, LimitUnit::Requests),
    ("input_tpm", 60, LimitUnit::Input),
    ("output_tpm", 60, LimitUnit::Output),
    ("tpm", 60, LimitUnit::Total),
    ("tpd", 86_400, LimitUnit::Total),
];

/// Quota ceilings across rate windows and concurrency.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub rps: Option<u64>,
    pub rpm: Option<u64>,
    pub rph: Option<u64>,
    pub rpd: Option<u64>,
    pub input_tpm: Option<u64>,
    pub output_tpm: Option<u64>,
    pub tpm: Option<u64>,
    pub tpd: Option<u64>,
    pub max_concurrent: Option<u64>,
}

impl Limits {
    /// Overlay explicitly set fields from `override_limits` onto `self`.
    pub fn merged(&self, override_limits: Option<&Limits>) -> Limits {
        let Some(ov) = override_limits else {
            return self.clone();
        };
        Limits {
            rps: ov.rps.or(self.rps),
            rpm: ov.rpm.or(self.rpm),
            rph: ov.rph.or(self.rph),
            rpd: ov.rpd.or(self.rpd),
            input_tpm: ov.input_tpm.or(self.input_tpm),
            output_tpm: ov.output_tpm.or(self.output_tpm),
            tpm: ov.tpm.or(self.tpm),
            tpd: ov.tpd.or(self.tpd),
            max_concurrent: ov.max_concurrent.or(self.max_concurrent),
        }
    }

    /// Look up any limit field by name, including `max_concurrent`.
    pub fn get(&self, name: &str) -> Option<u64> {
        match name {
            "rps" => self.rps,
            "rpm" => self.rpm,
            "rph" => self.rph,
            "rpd" => self.rpd,
            "input_tpm" => self.input_tpm,
            "output_tpm" => self.output_tpm,
            "tpm" => self.tpm,
            "tpd" => self.tpd,
            "max_concurrent" => self.max_concurrent,
            _ => None,
        }
    }

    /// Construct a `Limits` with only one rate limit field set.
    pub fn single_bucket(name: &str, value: u64) -> Self {
        let mut limits = Self::default();
        match name {
            "rps" => limits.rps = Some(value),
            "rpm" => limits.rpm = Some(value),
            "rph" => limits.rph = Some(value),
            "rpd" => limits.rpd = Some(value),
            "input_tpm" => limits.input_tpm = Some(value),
            "output_tpm" => limits.output_tpm = Some(value),
            "tpm" => limits.tpm = Some(value),
            "tpd" => limits.tpd = Some(value),
            "max_concurrent" => limits.max_concurrent = Some(value),
            _ => {}
        }
        limits
    }

    /// Active rate buckets (> 0) in canonical `LIMIT_KINDS` order.
    pub fn buckets(&self) -> Vec<(&'static str, u64, u64, LimitUnit)> {
        let mut active = Vec::new();
        for (name, window_s, unit) in LIMIT_KINDS {
            if let Some(val) = self.get(name)
                && val > 0
            {
                active.push((name, val, window_s, unit));
            }
        }
        active
    }
}

/// USD price per million tokens.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    pub cached_input_per_mtok: Option<f64>,
}

impl Price {
    fn validate(&self, context: &str) -> Result<(), ConfigError> {
        if !self.input_per_mtok.is_finite() || self.input_per_mtok < 0.0 {
            return Err(ConfigError(format!(
                "{context}: price.input_per_mtok {} must be finite and >= 0",
                self.input_per_mtok
            )));
        }
        if !self.output_per_mtok.is_finite() || self.output_per_mtok < 0.0 {
            return Err(ConfigError(format!(
                "{context}: price.output_per_mtok {} must be finite and >= 0",
                self.output_per_mtok
            )));
        }
        if let Some(cached) = self.cached_input_per_mtok
            && (!cached.is_finite() || cached < 0.0)
        {
            return Err(ConfigError(format!(
                "{context}: price.cached_input_per_mtok {cached} must be finite and >= 0"
            )));
        }
        Ok(())
    }
}

/// Same-deployment retry policy (disabled by default in favor of failover).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetryPolicy {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_retry_attempts")]
    pub max_attempts: usize,
    #[serde(default = "default_retry_delay")]
    pub base_delay_seconds: f64,
    #[serde(default = "default_true")]
    pub jitter: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            max_attempts: default_retry_attempts(),
            base_delay_seconds: default_retry_delay(),
            jitter: true,
        }
    }
}

/// Workspace-wide defaults for limits, timeouts, and cooldowns.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    #[serde(default)]
    pub limits: Limits,
    #[serde(default = "default_headroom")]
    pub headroom: f64,
    #[serde(default)]
    pub reservation: Reservation,
    #[serde(default)]
    pub window: Window,
    #[serde(default)]
    pub retry: RetryPolicy,
    #[serde(default = "default_max_wait_seconds")]
    pub max_wait_seconds: f64,
    #[serde(default = "default_request_timeout_seconds")]
    pub request_timeout_seconds: f64,
    #[serde(default = "default_cooldown_seconds")]
    pub cooldown_seconds: f64,
    #[serde(default = "default_error_cooldown_seconds")]
    pub error_cooldown_seconds: f64,
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u64,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            headroom: default_headroom(),
            reservation: Reservation::Strict,
            window: Window::TokenBucket,
            retry: RetryPolicy::default(),
            max_wait_seconds: default_max_wait_seconds(),
            request_timeout_seconds: default_request_timeout_seconds(),
            cooldown_seconds: default_cooldown_seconds(),
            error_cooldown_seconds: default_error_cooldown_seconds(),
            max_output_tokens: default_max_output_tokens(),
        }
    }
}

/// Upstream provider account configuration naming credential environment variables.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AccountConfig {
    pub provider: Provider,
    pub api_key_env: Option<String>,
    pub host_env: Option<String>,
    pub token_env: Option<String>,
    pub region: Option<String>,
    pub project_env: Option<String>,
    pub credentials_json_env: Option<String>,
    pub location: Option<String>,
    pub base_url: Option<String>,
    pub base_url_env: Option<String>,
    pub limits: Option<Limits>,
}

/// Single model deployment routed through an account.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentConfig {
    pub account: String,
    pub model_id: String,
    pub api: Option<WireApi>,
    pub limits: Option<Limits>,
    pub price: Option<Price>,
    pub reservation: Option<Reservation>,
    pub window: Option<Window>,
    #[serde(default)]
    pub exclude_capabilities: Vec<Capability>,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub extra_params: serde_json::Map<String, serde_json::Value>,
}

/// Model-level strategy and fallback chain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingConfig {
    #[serde(default)]
    pub strategy: Strategy,
    #[serde(default)]
    pub fallbacks: Vec<String>,
}

/// Logical model definition and ordered deployments.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    pub family: Family,
    #[serde(default = "default_capabilities")]
    pub capabilities: Vec<Capability>,
    pub max_output_tokens: Option<u64>,
    pub price: Option<Price>,
    pub deployments: Vec<DeploymentConfig>,
    #[serde(default)]
    pub routing: RoutingConfig,
}

/// Heuristic input/output token estimation parameters.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EstimationConfig {
    #[serde(default = "default_chars_per_token")]
    pub chars_per_token: f64,
    #[serde(default = "default_tokens_per_pdf_page")]
    pub tokens_per_pdf_page: BTreeMap<Family, u64>,
    #[serde(default = "default_tokens_per_image")]
    pub tokens_per_image: BTreeMap<Family, u64>,
    #[serde(default = "default_tokens_per_audio_second")]
    pub tokens_per_audio_second: BTreeMap<Family, u64>,
    #[serde(default = "default_audio_bytes_per_second")]
    pub audio_bytes_per_second: u64,
    #[serde(default = "default_tokens_per_video_mb")]
    pub tokens_per_video_mb: u64,
    #[serde(default = "default_bytes_per_token_other")]
    pub bytes_per_token_other: u64,
    #[serde(default = "default_safety_multiplier")]
    pub safety_multiplier: f64,
    #[serde(default = "default_output_ratio")]
    pub output_ratio: f64,
    #[serde(default = "default_output_floor")]
    pub output_floor: u64,
}

impl Default for EstimationConfig {
    fn default() -> Self {
        Self {
            chars_per_token: default_chars_per_token(),
            tokens_per_pdf_page: default_tokens_per_pdf_page(),
            tokens_per_image: default_tokens_per_image(),
            tokens_per_audio_second: default_tokens_per_audio_second(),
            audio_bytes_per_second: default_audio_bytes_per_second(),
            tokens_per_video_mb: default_tokens_per_video_mb(),
            bytes_per_token_other: default_bytes_per_token_other(),
            safety_multiplier: default_safety_multiplier(),
            output_ratio: default_output_ratio(),
            output_floor: default_output_floor(),
        }
    }
}

/// Fractional cap, reserve, and idle-lending policy on a deployment.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectQuota {
    pub cap: Option<f64>,
    pub reserve: Option<f64>,
    pub lend_idle: Option<bool>,
}

impl ProjectQuota {
    fn validate(&self, context: &str) -> Result<(), ConfigError> {
        if let Some(cap) = self.cap
            && (!cap.is_finite() || cap <= 0.0 || cap > 1.0)
        {
            return Err(ConfigError(format!("{context}: cap {cap} must be in (0, 1]")));
        }
        if let Some(reserve) = self.reserve
            && (!reserve.is_finite() || reserve <= 0.0 || reserve > 1.0)
        {
            return Err(ConfigError(format!(
                "{context}: reserve {reserve} must be in (0, 1]"
            )));
        }
        if let (Some(cap), Some(reserve)) = (self.cap, self.reserve)
            && reserve > cap
        {
            return Err(ConfigError(format!(
                "{context}: reserve {reserve} is larger than cap {cap}"
            )));
        }
        Ok(())
    }
}

/// Per-deployment project override: either a bare cap fraction or a full `ProjectQuota`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ProjectDeploymentOverride {
    Cap(f64),
    Quota(ProjectQuota),
}

/// Workload task quota ceiling and dedicated reservation within a project.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPolicy {
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub reserve: Limits,
    #[serde(default)]
    pub lend_idle: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Project-level fractional shares, absolute ceilings, and task policies.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    pub cap: Option<f64>,
    pub share: Option<f64>,
    pub reserve: Option<f64>,
    pub lend_idle: Option<bool>,
    #[serde(default)]
    pub deployments: BTreeMap<String, ProjectDeploymentOverride>,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub tasks: BTreeMap<String, TaskPolicy>,
}

impl ProjectConfig {
    /// Effective `ProjectQuota` for `deployment_id`, overlaying any deployment-specific entry.
    pub fn quota_for(&self, deployment_id: &str) -> ProjectQuota {
        let mut quota = ProjectQuota {
            cap: self.cap.or(self.share),
            reserve: self.reserve,
            lend_idle: self.lend_idle,
        };
        match self.deployments.get(deployment_id) {
            Some(ProjectDeploymentOverride::Cap(cap)) => {
                quota.cap = Some(*cap);
            }
            Some(ProjectDeploymentOverride::Quota(ov)) => {
                if ov.cap.is_some() {
                    quota.cap = ov.cap;
                }
                if ov.reserve.is_some() {
                    quota.reserve = ov.reserve;
                }
                if ov.lend_idle.is_some() {
                    quota.lend_idle = ov.lend_idle;
                }
            }
            None => {}
        }
        quota
    }
}

/// Redis connection configuration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RedisConfig {
    pub url: Option<String>,
    #[serde(default = "default_redis_url_env")]
    pub url_env: Option<String>,
}

impl Default for RedisConfig {
    fn default() -> Self {
        Self {
            url: None,
            url_env: default_redis_url_env(),
        }
    }
}

impl RedisConfig {
    /// Resolve the Redis URL from literal `url` or `url_env`.
    pub fn resolve(&self, env: &BTreeMap<String, String>) -> Option<String> {
        if let Some(url) = &self.url
            && !url.is_empty()
        {
            return Some(url.clone());
        }
        let env_name = self.url_env.as_deref()?;
        env.get(env_name).filter(|v| !v.is_empty()).cloned()
    }
}

/// Allowlist of accounts or deployments assigned to a gateway caller key.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct InferenceProfile {
    pub deployments: Vec<String>,
    pub accounts: Vec<String>,
}

impl InferenceProfile {
    pub fn allows(&self, deployment: &str, account: &str) -> bool {
        self.deployments.iter().any(|id| id == deployment)
            || self.accounts.iter().any(|name| name == account)
    }
}

/// Root TokenJuggler YAML configuration shared with Python `tokenjuggler.settings.Config`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_namespace")]
    pub namespace: String,
    #[serde(default)]
    pub redis: RedisConfig,
    #[serde(default)]
    pub defaults: Defaults,
    pub accounts: BTreeMap<String, AccountConfig>,
    pub models: BTreeMap<String, ModelConfig>,
    #[serde(default)]
    pub estimation: EstimationConfig,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, InferenceProfile>,
}

impl Config {
    /// Canonical `<model>@<account>` identifiers across all models.
    pub fn deployment_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for (model_name, model) in &self.models {
            for dep in &model.deployments {
                ids.push(format!("{model_name}@{}", dep.account));
            }
        }
        ids
    }

    fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        if !self.defaults.headroom.is_finite()
            || self.defaults.headroom <= 0.0
            || self.defaults.headroom > 1.0
        {
            return Err(ConfigError(format!(
                "defaults.headroom {} must be finite and in (0, 1]",
                self.defaults.headroom
            )));
        }
        if !self.defaults.max_wait_seconds.is_finite()
            || self.defaults.max_wait_seconds < 0.0
            || self.defaults.max_wait_seconds > 86_400.0
        {
            return Err(ConfigError(format!(
                "defaults.max_wait_seconds {} must be finite and in [0, 86400]",
                self.defaults.max_wait_seconds
            )));
        }
        if !self.defaults.request_timeout_seconds.is_finite()
            || self.defaults.request_timeout_seconds <= 0.0
            || self.defaults.request_timeout_seconds > 86_400.0
        {
            return Err(ConfigError(format!(
                "defaults.request_timeout_seconds {} must be finite and in (0, 86400]",
                self.defaults.request_timeout_seconds
            )));
        }
        if !self.defaults.cooldown_seconds.is_finite()
            || self.defaults.cooldown_seconds <= 0.0
            || self.defaults.cooldown_seconds > 86_400.0
        {
            return Err(ConfigError(format!(
                "defaults.cooldown_seconds {} must be finite and in (0, 86400]",
                self.defaults.cooldown_seconds
            )));
        }
        if !self.defaults.error_cooldown_seconds.is_finite()
            || self.defaults.error_cooldown_seconds <= 0.0
            || self.defaults.error_cooldown_seconds > 86_400.0
        {
            return Err(ConfigError(format!(
                "defaults.error_cooldown_seconds {} must be finite and in (0, 86400]",
                self.defaults.error_cooldown_seconds
            )));
        }
        if !self.defaults.retry.base_delay_seconds.is_finite()
            || self.defaults.retry.base_delay_seconds < 0.0
            || self.defaults.retry.base_delay_seconds > 86_400.0
        {
            return Err(ConfigError(format!(
                "defaults.retry.base_delay_seconds {} must be finite and in [0, 86400]",
                self.defaults.retry.base_delay_seconds
            )));
        }
        if !self.estimation.chars_per_token.is_finite() || self.estimation.chars_per_token <= 0.0 {
            return Err(ConfigError(format!(
                "estimation.chars_per_token {} must be finite and > 0",
                self.estimation.chars_per_token
            )));
        }
        if !self.estimation.safety_multiplier.is_finite() || self.estimation.safety_multiplier < 1.0 {
            return Err(ConfigError(format!(
                "estimation.safety_multiplier {} must be finite and >= 1.0",
                self.estimation.safety_multiplier
            )));
        }
        if !self.estimation.output_ratio.is_finite() || self.estimation.output_ratio < 0.0 {
            return Err(ConfigError(format!(
                "estimation.output_ratio {} must be finite and >= 0",
                self.estimation.output_ratio
            )));
        }
        self.validate_model_references()?;
        self.validate_projects()?;
        self.validate_profiles()?;
        Ok(())
    }

    fn validate_profiles(&self) -> Result<(), ConfigError> {
        let deployment_ids = self.deployment_ids();
        for (name, profile) in &self.profiles {
            for account in &profile.accounts {
                if !self.accounts.contains_key(account) {
                    return Err(ConfigError(format!("profile {name:?}: unknown account {account:?}")));
                }
            }
            for deployment in &profile.deployments {
                if !deployment_ids.contains(deployment) {
                    return Err(ConfigError(format!("profile {name:?}: unknown deployment {deployment:?}")));
                }
            }
        }
        Ok(())
    }

    fn validate_model_references(&self) -> Result<(), ConfigError> {
        for (acc_name, acc) in &self.accounts {
            if acc.base_url.is_some() && acc.base_url_env.is_some() {
                return Err(ConfigError(format!(
                    "account {acc_name:?}: set either base_url or base_url_env, not both"
                )));
            }
        }
        for (name, model) in &self.models {
            if let Some(price) = &model.price {
                price.validate(&format!("model {name:?}"))?;
            }
            for dep in &model.deployments {
                if let Some(price) = &dep.price {
                    price.validate(&format!("deployment {name}@{}", dep.account))?;
                }
                if !self.accounts.contains_key(&dep.account) {
                    return Err(ConfigError(format!(
                        "model {name:?}: unknown account {:?}",
                        dep.account
                    )));
                }
            }
            for fallback in &model.routing.fallbacks {
                if !self.models.contains_key(fallback) {
                    return Err(ConfigError(format!(
                        "model {name:?}: unknown fallback {fallback:?}"
                    )));
                }
                if fallback == name {
                    return Err(ConfigError(format!(
                        "model {name:?} lists itself as a fallback"
                    )));
                }
            }
        }
        Ok(())
    }

    fn validate_projects(&mut self) -> Result<(), ConfigError> {
        let known_ids = self.deployment_ids();
        for (proj_name, proj) in &mut self.projects {
            if let Some(cap) = proj.cap
                && !cap.is_finite()
            {
                return Err(ConfigError(format!(
                    "project {proj_name:?}: cap {cap} must be finite"
                )));
            }
            if let Some(share) = proj.share {
                if !share.is_finite() {
                    return Err(ConfigError(format!(
                        "project {proj_name:?}: share {share} must be finite"
                    )));
                }
                if let Some(cap) = proj.cap
                    && (cap - share).abs() > f64::EPSILON
                {
                    return Err(ConfigError(format!(
                        "project {proj_name:?}: set `cap` or its old name `share`, not both"
                    )));
                }
                proj.cap = Some(share);
            }
            ProjectQuota {
                cap: proj.cap,
                reserve: proj.reserve,
                lend_idle: proj.lend_idle,
            }
            .validate(&format!("project {proj_name:?}"))?;

            for dep_id in proj.deployments.keys() {
                if !known_ids.contains(dep_id) {
                    return Err(ConfigError(format!(
                        "project {proj_name:?}: unknown deployment {dep_id:?}"
                    )));
                }
                proj.quota_for(dep_id)
                    .validate(&format!("project {proj_name:?} on {dep_id:?}"))?;
            }
            validate_project_tasks(proj_name, proj)?;
        }

        for dep_id in &known_ids {
            let reserved: f64 = self
                .projects
                .values()
                .filter_map(|p| p.quota_for(dep_id).reserve)
                .sum();
            if reserved > 1.0 + 1e-9 {
                return Err(ConfigError(format!(
                    "project reserves on {dep_id:?} add up to {reserved:.2}, over 1.0"
                )));
            }
        }
        Ok(())
    }
}

fn validate_project_tasks(proj_name: &str, proj: &ProjectConfig) -> Result<(), ConfigError> {
    for task_name in proj.tasks.keys() {
        if !is_valid_task_id(task_name) {
            return Err(ConfigError(format!(
                "invalid task id {task_name:?}: use letters, digits, _, . or -"
            )));
        }
    }

    let mut all_kinds: Vec<&str> = LIMIT_KINDS.iter().map(|(k, _, _)| *k).collect();
    all_kinds.push("max_concurrent");
    for kind in all_kinds {
        let mut total_reserved = 0_u64;
        for (task_name, task) in &proj.tasks {
            let reserved = task.reserve.get(kind).unwrap_or(0);
            if let Some(ceiling) = task.limits.get(kind)
                && reserved > 0
                && ceiling > 0
                && reserved > ceiling
            {
                return Err(ConfigError(format!(
                    "task {task_name:?}: {kind} reserve exceeds its limit"
                )));
            }
            if task.enabled {
                total_reserved += reserved;
            }
        }
        if total_reserved > 0 {
            let parent = proj.limits.get(kind).unwrap_or(0);
            if parent == 0 || total_reserved > parent {
                return Err(ConfigError(format!(
                    "project {proj_name:?}: task {kind} reserves need a project limit >= {total_reserved}"
                )));
            }
        }
    }
    Ok(())
}

/// Check whether `name` matches `[A-Za-z0-9_.-]+`.
pub fn is_valid_task_id(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Parse and validate YAML text into a `Config`.
pub fn parse_config(yaml_text: &str) -> Result<Config, ConfigError> {
    let mut config: Config =
        serde_yaml::from_str(yaml_text).map_err(|err| ConfigError(err.to_string()))?;
    config.normalize_and_validate()?;
    Ok(config)
}

/// Load and validate a YAML file from disk.
pub fn load_config(path: impl AsRef<Path>) -> Result<Config, ConfigError> {
    let text = std::fs::read_to_string(path.as_ref()).map_err(|err| {
        ConfigError(format!(
            "failed to read config {}: {err}",
            path.as_ref().display()
        ))
    })?;
    parse_config(&text)
}

fn default_namespace() -> String {
    "tj".to_string()
}

fn default_redis_url_env() -> Option<String> {
    Some("REDIS_URL".to_string())
}

fn default_headroom() -> f64 {
    0.95
}

fn default_max_wait_seconds() -> f64 {
    60.0
}

fn default_request_timeout_seconds() -> f64 {
    180.0
}

fn default_cooldown_seconds() -> f64 {
    20.0
}

fn default_error_cooldown_seconds() -> f64 {
    300.0
}

fn default_max_output_tokens() -> u64 {
    4096
}

fn default_retry_attempts() -> usize {
    2
}

fn default_retry_delay() -> f64 {
    0.5
}

fn default_true() -> bool {
    true
}

fn default_weight() -> u32 {
    1
}

fn default_capabilities() -> Vec<Capability> {
    vec![
        Capability::Text,
        Capability::Image,
        Capability::Pdf,
        Capability::JsonSchema,
    ]
}

fn default_chars_per_token() -> f64 {
    3.5
}

fn default_tokens_per_pdf_page() -> BTreeMap<Family, u64> {
    BTreeMap::from([
        (Family::Gpt, 1500),
        (Family::Gemini, 560),
        (Family::Claude, 2000),
    ])
}

fn default_tokens_per_image() -> BTreeMap<Family, u64> {
    BTreeMap::from([
        (Family::Gpt, 1100),
        (Family::Gemini, 1100),
        (Family::Claude, 1600),
    ])
}

fn default_tokens_per_audio_second() -> BTreeMap<Family, u64> {
    BTreeMap::from([
        (Family::Gpt, 10),
        (Family::Gemini, 32),
        (Family::Claude, 32),
    ])
}

fn default_audio_bytes_per_second() -> u64 {
    16_000
}

fn default_tokens_per_video_mb() -> u64 {
    10_000
}

fn default_bytes_per_token_other() -> u64 {
    4
}

fn default_safety_multiplier() -> f64 {
    1.15
}

fn default_output_ratio() -> f64 {
    0.4
}

fn default_output_floor() -> u64 {
    256
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_starter_yaml_and_merges_project_quotas() {
        let yaml = r#"
namespace: tj
accounts:
  openai_main:
    provider: openai
    api_key_env: OPENAI_API_KEY
models:
  gpt-5.4:
    family: gpt
    deployments:
      - account: openai_main
        model_id: gpt-5.4-2026
        limits:
          rpm: 120
projects:
  search:
    share: 0.6
    limits:
      max_concurrent: 4
    tasks:
      index:
        limits:
          max_concurrent: 3
        reserve:
          max_concurrent: 2
"#;
        let cfg = parse_config(yaml).expect("valid config");
        assert_eq!(cfg.projects["search"].cap, Some(0.6));
        assert_eq!(
            cfg.projects["search"].quota_for("gpt-5.4@openai_main").cap,
            Some(0.6)
        );
    }

    #[test]
    fn rejects_overcommitted_project_reserves() {
        let yaml = r#"
accounts:
  a:
    provider: openai
    api_key_env: KEY
models:
  m:
    family: gpt
    deployments:
      - account: a
        model_id: x
projects:
  p1:
    reserve: 0.7
  p2:
    reserve: 0.4
"#;
        let err = parse_config(yaml).expect_err("reserves > 1.0 must fail");
        assert!(err.0.contains("over 1.0"));
    }
}
