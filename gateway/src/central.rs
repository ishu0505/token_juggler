//! Central Redis configuration reader (`{namespace}:config`) and atomic reload state.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use redis::AsyncCommands;
use redis::aio::ConnectionManager;

use crate::config::{Config, ConfigError, parse_config};
use crate::lua::namespace_key;
use crate::registry::Registry;

/// Immutable configuration snapshot swapped atomically on central reload.
#[derive(Debug)]
pub struct ConfigSnapshot {
    pub registry: Registry,
    pub version: Option<i64>,
}

/// Reads central configuration pushed by `tokenjuggler config push` from `{ns}:config`.
#[derive(Clone)]
pub struct CentralConfig {
    redis: ConnectionManager,
    namespace: String,
    key: String,
}

impl CentralConfig {
    /// Bind to `{namespace}:config` on `redis`.
    pub fn new(redis: ConnectionManager, namespace: impl Into<String>) -> Self {
        let namespace = namespace.into();
        let key = namespace_key(&namespace, &["config"]);
        Self {
            redis,
            namespace,
            key,
        }
    }

    /// Namespace managed by this reader.
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Fetch the current version integer from `{ns}:config` (`0` when absent).
    pub async fn version(&self) -> Result<i64, redis::RedisError> {
        let mut conn = self.redis.clone();
        let raw: Option<String> = conn.hget(&self.key, "version").await?;
        Ok(raw.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0))
    }

    /// Fetch `(version, yaml)` from `{ns}:config`, or `None` when no config was pushed.
    pub async fn fetch(&self) -> Result<Option<(i64, String)>, ConfigError> {
        let mut conn = self.redis.clone();
        let map: BTreeMap<String, String> = conn
            .hgetall(&self.key)
            .await
            .map_err(|err| ConfigError(format!("redis central fetch failed: {err}")))?;
        if map.is_empty() {
            return Ok(None);
        }
        let version = map
            .get("version")
            .ok_or_else(|| ConfigError("central config missing `version` field".to_string()))?
            .parse::<i64>()
            .map_err(|err| ConfigError(format!("invalid central version: {err}")))?;
        let yaml = map
            .get("yaml")
            .ok_or_else(|| ConfigError("central config missing `yaml` field".to_string()))?
            .clone();
        Ok(Some((version, yaml)))
    }
}

/// Thread-safe holder for the active `ConfigSnapshot` with central hot-reload.
pub struct SnapshotStore {
    current: RwLock<Arc<ConfigSnapshot>>,
    central: Option<CentralConfig>,
    env: BTreeMap<String, String>,
    reload_lock: tokio::sync::Mutex<()>,
}

impl SnapshotStore {
    /// Initialize from a static `Config` (no central Redis reload).
    pub fn from_static(config: Config, env: BTreeMap<String, String>) -> Self {
        let snapshot = Arc::new(ConfigSnapshot {
            registry: Registry::new(config, &env),
            version: None,
        });
        Self {
            current: RwLock::new(snapshot),
            central: None,
            env,
            reload_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Connect to `{namespace}:config` in Redis and load the initial snapshot.
    pub async fn connect_central(
        redis: ConnectionManager,
        namespace: &str,
        env: BTreeMap<String, String>,
    ) -> Result<Self, ConfigError> {
        let central = CentralConfig::new(redis, namespace);
        let Some((version, yaml)) = central.fetch().await? else {
            return Err(ConfigError(format!(
                "no config has been pushed to namespace {namespace:?} on this Redis"
            )));
        };
        let config = parse_config(&yaml)?;
        if config.namespace != namespace {
            return Err(ConfigError(
                "central config belongs to a different namespace".to_string(),
            ));
        }
        let snapshot = Arc::new(ConfigSnapshot {
            registry: Registry::new(config, &env),
            version: Some(version),
        });
        Ok(Self {
            current: RwLock::new(snapshot),
            central: Some(central),
            env,
            reload_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Return a cheap `Arc` clone of the active snapshot so in-flight calls stay isolated.
    pub fn load(&self) -> Arc<ConfigSnapshot> {
        self.current
            .read()
            .expect("config snapshot lock poisoned")
            .clone()
    }

    /// Whether central Redis config reload is active.
    pub fn is_central(&self) -> bool {
        self.central.is_some()
    }

    /// Check `{ns}:config` version and atomically swap in a newer valid snapshot if changed.
    pub async fn reload_if_changed(&self) -> Result<bool, ConfigError> {
        let Some(central) = &self.central else {
            return Ok(false);
        };
        let _guard = self.reload_lock.lock().await;
        let current_version = self.load().version;
        let remote_version = central
            .version()
            .await
            .map_err(|err| ConfigError(format!("redis version check failed: {err}")))?;
        if Some(remote_version) == current_version {
            return Ok(false);
        }
        let Some((version, yaml)) = central.fetch().await? else {
            return Ok(false);
        };
        let config = parse_config(&yaml)?;
        if config.namespace != central.namespace() {
            return Err(ConfigError(format!(
                "central config v{version} is for another namespace"
            )));
        }
        let next = Arc::new(ConfigSnapshot {
            registry: Registry::new(config, &self.env),
            version: Some(version),
        });
        *self
            .current
            .write()
            .expect("config snapshot lock poisoned") = next;
        tracing::info!(version, "switched to central config");
        Ok(true)
    }
}
