//! Usage and cost accounting matching `tokenjuggler.tracking`.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::Price;
use crate::lua::{namespace_key, percent_encode_strict};

/// Granularity `(name, bucket_seconds, ttl_ms)` matching Python `GRANULARITY`.
pub const GRANULARITIES: [(&str, u64, u64); 3] = [
    ("minute", 60, 2 * 3_600 * 1_000),
    ("hour", 3_600, 8 * 86_400 * 1_000),
    ("day", 86_400, 90 * 86_400 * 1_000),
];

/// Max capped length of `{ns}:calls` Redis stream.
pub const STREAM_MAXLEN: u64 = 100_000;

/// Token counts for one completed call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cached_input_tokens: u64,
}

impl Usage {
    /// Total billed tokens (`input + output`).
    pub fn total_tokens(self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// Compute USD cost for one call, or `None` when unpriced.
pub fn cost_usd(price: Option<&Price>, usage: Usage) -> Option<f64> {
    let p = price?;
    let cached = usage.cached_input_tokens.min(usage.input_tokens);
    let cached_rate = p.cached_input_per_mtok.unwrap_or(p.input_per_mtok);
    let uncached = usage.input_tokens.saturating_sub(cached) as f64;
    Some(
        (uncached * p.input_per_mtok
            + (cached as f64) * cached_rate
            + (usage.output_tokens as f64) * p.output_per_mtok)
            / 1_000_000.0,
    )
}

/// One provider attempt record persisted during `settle.lua`.
#[derive(Debug, Clone)]
pub struct CallRecord {
    pub project: Option<String>,
    pub model: String,
    pub deployment: String,
    pub provider: String,
    pub outcome: String,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
    pub latency_ms: f64,
    pub overhead_ms: f64,
    pub job_id: Option<String>,
    pub task_id: Option<String>,
    pub usage_estimated: bool,
    pub error: String,
    pub at: f64,
}

impl CallRecord {
    /// Current Unix timestamp in seconds.
    pub fn now_unix_secs() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }

    /// Flatten into string fields matching Python `CallRecord.as_stream_entry()`.
    pub fn as_stream_entry(&self) -> Vec<(String, String)> {
        vec![
            ("project".into(), self.project.clone().unwrap_or_default()),
            ("model".into(), self.model.clone()),
            ("deployment".into(), self.deployment.clone()),
            ("provider".into(), self.provider.clone()),
            ("outcome".into(), self.outcome.clone()),
            (
                "cost_usd".into(),
                self.cost_usd.map(|c| c.to_string()).unwrap_or_default(),
            ),
            ("latency_ms".into(), self.latency_ms.to_string()),
            ("overhead_ms".into(), self.overhead_ms.to_string()),
            ("job_id".into(), self.job_id.clone().unwrap_or_default()),
            ("task_id".into(), self.task_id.clone().unwrap_or_default()),
            (
                "usage_estimated".into(),
                if self.usage_estimated { "True" } else { "False" }.into(),
            ),
            ("error".into(), self.error.clone()),
            ("at".into(), self.at.to_string()),
            ("input_tokens".into(), self.usage.input_tokens.to_string()),
            ("output_tokens".into(), self.usage.output_tokens.to_string()),
            (
                "reasoning_tokens".into(),
                self.usage.reasoning_tokens.to_string(),
            ),
            (
                "cached_input_tokens".into(),
                self.usage.cached_input_tokens.to_string(),
            ),
        ]
    }
}

/// `(stream_key, maxlen, flat_kv_pairs)` appended via `XADD` in `settle.lua`.
pub type StreamEntryWrite = (String, u64, Vec<(String, String)>);

/// Redis usage rollup, index, and stream mutations bundled into `settle.lua`.
#[derive(Debug, Clone)]
pub struct UsageWrite {
    pub rollup_keys: Vec<(String, u64)>,
    pub fields: BTreeMap<String, i64>,
    pub index: Option<(String, String)>,
    pub stream: Option<StreamEntryWrite>,
    pub extra_indexes: Vec<(String, String)>,
}

/// Build the `UsageWrite` matching Python `Tracker.usage_write()`.
pub fn build_usage_write(namespace: &str, record: &CallRecord) -> UsageWrite {
    let project = record.project.as_deref().unwrap_or("-");
    let mut rollup_keys = Vec::with_capacity(6);
    for (gran, seconds, ttl_ms) in GRANULARITIES {
        let bucket = (record.at as u64 / seconds).to_string();
        rollup_keys.push((
            namespace_key(namespace, &["u", project, &record.deployment, gran, &bucket]),
            ttl_ms,
        ));
        if let Some(task_id) = &record.task_id {
            let enc_proj = percent_encode_strict(project);
            rollup_keys.push((
                namespace_key(
                    namespace,
                    &["ut", &enc_proj, task_id, &record.deployment, gran, &bucket],
                ),
                ttl_ms,
            ));
        }
    }

    let mut fields = BTreeMap::new();
    fields.insert("requests".into(), 1);
    fields.insert(
        "estimated_requests".into(),
        i64::from(record.usage_estimated),
    );
    fields.insert("errors".into(), i64::from(record.outcome != "ok"));
    fields.insert("input_tokens".into(), record.usage.input_tokens as i64);
    fields.insert("output_tokens".into(), record.usage.output_tokens as i64);
    fields.insert(
        "reasoning_tokens".into(),
        record.usage.reasoning_tokens as i64,
    );
    fields.insert(
        "cached_input_tokens".into(),
        record.usage.cached_input_tokens as i64,
    );
    fields.insert(
        "cost_micro_usd".into(),
        (record.cost_usd.unwrap_or(0.0) * 1_000_000.0).round() as i64,
    );
    fields.insert(
        "unpriced".into(),
        i64::from(record.cost_usd.is_none() && (record.outcome == "ok" || record.usage_estimated)),
    );
    fields.insert("latency_ms_sum".into(), record.latency_ms.round() as i64);
    fields.insert(
        "overhead_us_sum".into(),
        (record.overhead_ms * 1_000.0).round() as i64,
    );

    let extra_indexes = if let Some(task_id) = &record.task_id {
        // Match Python `json.dumps([project, task_id, deployment])` (ensure_ascii=True + `", "`)
        // so mixed Python+Rust deployments share one deduplicated Redis Set member in `{ns}:ut:idx`.
        let member = format!(
            "[{}, {}, {}]",
            json_string_ascii(project),
            json_string_ascii(task_id),
            json_string_ascii(&record.deployment),
        );
        vec![(namespace_key(namespace, &["ut", "idx"]), member)]
    } else {
        Vec::new()
    };

    UsageWrite {
        rollup_keys,
        fields,
        index: Some((
            namespace_key(namespace, &["u", "idx"]),
            format!("{project}|{}", record.deployment),
        )),
        stream: Some((
            namespace_key(namespace, &["calls"]),
            STREAM_MAXLEN,
            record.as_stream_entry(),
        )),
        extra_indexes,
    }
}

/// Encode a JSON string with non-ASCII characters escaped as `\uXXXX`, matching Python `json.dumps`.
fn json_string_ascii(s: &str) -> String {
    let raw = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut buf = [0u16; 2];
            for unit in ch.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_usd_matches_python_formula() {
        let price = Price {
            input_per_mtok: 2.5,
            output_per_mtok: 10.0,
            cached_input_per_mtok: Some(0.5),
        };
        let usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 500_000,
            reasoning_tokens: 100_000,
            cached_input_tokens: 400_000,
        };
        let cost = cost_usd(Some(&price), usage).unwrap();
        // 0.6M * 2.5 + 0.4M * 0.5 + 0.5M * 10.0 = 1.5 + 0.2 + 5.0 = 6.7
        assert!((cost - 6.7).abs() < 1e-9);
    }

    #[test]
    fn usage_write_builds_matching_keys_and_fields() {
        let rec = CallRecord {
            project: Some("team/a".into()),
            model: "fast".into(),
            deployment: "fast@openai".into(),
            provider: "openai".into(),
            outcome: "ok".into(),
            usage: Usage {
                input_tokens: 100,
                output_tokens: 50,
                reasoning_tokens: 0,
                cached_input_tokens: 0,
            },
            cost_usd: Some(0.001),
            latency_ms: 42.4,
            overhead_ms: 0.5,
            job_id: Some("job-1".into()),
            task_id: Some("extract".into()),
            usage_estimated: false,
            error: String::new(),
            at: 3600.0,
        };
        let write = build_usage_write("tj", &rec);
        assert_eq!(write.rollup_keys.len(), 6);
        assert_eq!(write.rollup_keys[0].0, "{tj}:u:team/a:fast@openai:minute:60");
        assert_eq!(
            write.rollup_keys[1].0,
            "{tj}:ut:team%2Fa:extract:fast@openai:minute:60"
        );
        assert_eq!(write.fields["cost_micro_usd"], 1000);
        assert_eq!(write.fields["overhead_us_sum"], 500);
        assert_eq!(
            write.index.unwrap(),
            ("{tj}:u:idx".into(), "team/a|fast@openai".into())
        );
        assert_eq!(
            write.extra_indexes,
            vec![(
                "{tj}:ut:idx".into(),
                "[\"team/a\", \"extract\", \"fast@openai\"]".into()
            )]
        );
    }
}
