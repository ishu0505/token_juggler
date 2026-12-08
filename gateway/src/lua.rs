//! Shared Redis Lua scripts and canonical key helpers matching `tokenjuggler.limiter`.

use std::collections::HashMap;

/// Atomic route selection, GCRA bucket check, and concurrency lease script.
pub const ACQUIRE_LUA: &str = include_str!("../../src/tokenjuggler/limiter/lua/acquire.lua");

/// Atomic reservation adjustment, lease release, and usage rollup script.
pub const SETTLE_LUA: &str = include_str!("../../src/tokenjuggler/limiter/lua/settle.lua");

/// Active concurrency lease renewal script.
pub const RENEW_LUA: &str = include_str!("../../src/tokenjuggler/limiter/lua/renew.lua");

/// Expiring worker and call runtime observation script.
pub const OBSERVE_LUA: &str = include_str!("../../src/tokenjuggler/limiter/lua/observe.lua");

/// Collects unique Redis keys and returns 1-based Lua `KEYS` indexes.
#[derive(Debug, Default)]
pub struct KeyTable {
    keys: Vec<String>,
    index: HashMap<String, usize>,
}

impl KeyTable {
    /// Create an empty key table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert `key` if absent and return its 1-based Lua `KEYS` index.
    pub fn intern(&mut self, key: impl Into<String>) -> usize {
        let key = key.into();
        if let Some(&existing) = self.index.get(&key) {
            return existing;
        }
        self.keys.push(key.clone());
        let next_index = self.keys.len();
        self.index.insert(key, next_index);
        next_index
    }

    /// Consume the table and return the ordered Redis `KEYS` slice.
    pub fn into_keys(self) -> Vec<String> {
        self.keys
    }

    /// Borrow the ordered Redis `KEYS` slice.
    pub fn keys(&self) -> &[String] {
        &self.keys
    }
}

/// Format a hash-tagged Redis key `{namespace}:part1:part2` so a namespace stays in one cluster slot.
pub fn namespace_key(namespace: &str, parts: &[&str]) -> String {
    let mut out = format!("{{{namespace}}}");
    for part in parts {
        out.push(':');
        out.push_str(part);
    }
    out
}

/// Percent-encode every byte outside RFC 3986 unreserved characters, matching Python `quote(s, safe="")`.
pub fn percent_encode_strict(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lua_sources_are_non_empty_and_embedded() {
        assert!(ACQUIRE_LUA.contains("cjson.decode"));
        assert!(SETTLE_LUA.contains("HINCRBY"));
        assert!(RENEW_LUA.contains("ZSCORE"));
        assert!(OBSERVE_LUA.contains("ZRANGEBYSCORE"));
    }

    #[test]
    fn key_table_assigns_one_based_deduplicated_indexes() {
        let mut table = KeyTable::new();
        assert_eq!(table.intern("{tj}:cool:m@a"), 1);
        assert_eq!(table.intern("{tj}:b:d:m@a:rpm"), 2);
        assert_eq!(table.intern("{tj}:cool:m@a"), 1);
        assert_eq!(table.keys(), &["{tj}:cool:m@a", "{tj}:b:d:m@a:rpm"]);
    }

    #[test]
    fn namespace_key_and_percent_encoding_match_python() {
        assert_eq!(namespace_key("tj", &["cool", "gpt@openai"]), "{tj}:cool:gpt@openai");
        assert_eq!(
            percent_encode_strict("team-a_1.prod~x/y:z w"),
            "team-a_1.prod~x%2Fy%3Az%20w"
        );
    }
}
