//! Pre-call token estimation and wire-API payload helpers matching `estimate.py` & `transport.py`.

use base64::Engine as _;
use serde_json::{Map, Value};

use crate::config::{EstimationConfig, Family, WireApi};
use crate::registry::Deployment;
use crate::tracking::Usage;

const PDF_BYTES_PER_PAGE_FALLBACK: usize = 60_000;
const MIN_BLOB_CHARS: usize = 1024;
const MIME_KEYS: [&str; 3] = ["mime_type", "mimeType", "media_type"];

/// Count `/Type /Page` markers in raw PDF bytes (excluding `/Type /Pages`), falling back to size.
pub fn pdf_pages(data: &[u8]) -> u64 {
    let mut pages = 0_u64;
    let needle = b"/Type";
    let mut i = 0;
    while i + needle.len() < data.len() {
        if &data[i..i + needle.len()] == needle {
            let mut j = i + needle.len();
            while j < data.len() && data[j].is_ascii_whitespace() {
                j += 1;
            }
            if data[j..].starts_with(b"/Page") {
                let after = j + 5;
                if after >= data.len() || !data[after].is_ascii_alphabetic() {
                    pages += 1;
                    i = after;
                    continue;
                }
            }
        }
        i += 1;
    }
    if pages > 0 {
        pages
    } else {
        (data.len().div_ceil(PDF_BYTES_PER_PAGE_FALLBACK) as u64).max(1)
    }
}

/// Duration in seconds from a WAV header when present, else estimated from byte length.
pub fn audio_seconds(data: &[u8], fallback_bytes_per_second: u64) -> f64 {
    if data.len() >= 44 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        let byte_rate = u32::from_le_bytes([data[28], data[29], data[30], data[31]]);
        if byte_rate > 0 {
            return (data.len() - 44) as f64 / byte_rate as f64;
        }
    }
    data.len() as f64 / fallback_bytes_per_second.max(1) as f64
}

fn file_tokens(mime: &str, data: &[u8], family: Family, cfg: &EstimationConfig) -> f64 {
    let lower = mime.to_ascii_lowercase();
    if lower == "application/pdf" {
        let per_page = cfg.tokens_per_pdf_page.get(&family).copied().unwrap_or(1500);
        return (pdf_pages(data) * per_page) as f64;
    }
    if lower.starts_with("image/") {
        return cfg.tokens_per_image.get(&family).copied().unwrap_or(1000) as f64;
    }
    if lower.starts_with("audio/") {
        let per_sec = cfg
            .tokens_per_audio_second
            .get(&family)
            .copied()
            .unwrap_or(32);
        return audio_seconds(data, cfg.audio_bytes_per_second) * per_sec as f64;
    }
    if lower.starts_with("video/") {
        return (data.len() as f64 / 1_000_000.0) * cfg.tokens_per_video_mb as f64;
    }
    if lower.starts_with("text/") || lower == "application/json" {
        return data.len() as f64 / cfg.chars_per_token;
    }
    data.len() as f64 / cfg.bytes_per_token_other.max(1) as f64
}

fn looks_like_base64(s: &str) -> bool {
    s.bytes()
        .take(4096)
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'\n' | b'\r' | b' ' | b'\t'))
}

fn decode_as_file(value: &str, mime_hint: Option<&str>) -> Option<(String, Vec<u8>)> {
    let (mime, payload) = if value.starts_with("data:") {
        let prefix_end = value.len().min(200);
        if !value.as_bytes()[..prefix_end]
            .windows(8)
            .any(|w| w == b";base64,")
        {
            return None;
        }
        let (header, rest) = value.split_once(',')?;
        let mime = header[5..].split(';').next().unwrap_or("").to_string();
        (mime, rest)
    } else if value.len() >= MIN_BLOB_CHARS && mime_hint.is_some() && looks_like_base64(value) {
        (mime_hint?.to_string(), value)
    } else {
        return None;
    };

    let cleaned: String = payload.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(cleaned.as_bytes())
        .ok()?;
    Some((mime, bytes))
}

/// Estimate input tokens from a raw provider JSON body, matching `estimate_body_input_tokens`.
pub fn estimate_body_input_tokens(body: &Value, family: Family, cfg: &EstimationConfig) -> u64 {
    fn walk(
        node: &Value,
        mime_hint: Option<&str>,
        family: Family,
        cfg: &EstimationConfig,
        chars: &mut usize,
        tokens: &mut f64,
    ) {
        match node {
            Value::Object(map) => {
                let local_hint = MIME_KEYS
                    .iter()
                    .find_map(|k| map.get(*k).and_then(Value::as_str))
                    .or(mime_hint);
                for (k, v) in map {
                    if matches!(k.as_str(), "model" | "type" | "role" | "mime_type" | "mimeType" | "media_type") {
                        continue;
                    }
                    walk(v, local_hint, family, cfg, chars, tokens);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, mime_hint, family, cfg, chars, tokens);
                }
            }
            Value::String(s) => {
                if let Some((mime, bytes)) = decode_as_file(s, mime_hint) {
                    *tokens += file_tokens(&mime, &bytes, family, cfg);
                } else {
                    *chars += s.chars().count();
                }
            }
            _ => {}
        }
    }

    let mut chars = 0_usize;
    let mut tokens = 0.0_f64;
    walk(body, None, family, cfg, &mut chars, &mut tokens);
    tokens += chars as f64 / cfg.chars_per_token;
    (tokens * cfg.safety_multiplier).ceil() as u64
}

/// Estimate input tokens for an OpenAI-compatible embeddings body.
///
/// `input` may be a string, an array of strings, an array of token ids, or an
/// array of token-id arrays. Strings use `chars_per_token`; token ids count 1:1.
/// Other fields (`model`, `encoding_format`, `dimensions`, `user`) are not billed.
pub fn estimate_embedding_input_tokens(body: &Value, cfg: &EstimationConfig) -> u64 {
    fn walk(node: &Value, chars: &mut usize, ids: &mut u64) {
        match node {
            Value::String(s) => *chars += s.chars().count(),
            Value::Number(_) => *ids += 1,
            Value::Array(items) => items.iter().for_each(|i| walk(i, chars, ids)),
            _ => {}
        }
    }
    let mut chars = 0_usize;
    let mut ids = 0_u64;
    if let Some(input) = body.get("input") {
        walk(input, &mut chars, &mut ids);
    }
    let tokens = chars as f64 / cfg.chars_per_token + ids as f64;
    (tokens * cfg.safety_multiplier).ceil() as u64
}

/// Estimate input tokens for any supported wire API body.
pub fn estimate_request_input_tokens(
    api: WireApi,
    body: &Value,
    family: Family,
    cfg: &EstimationConfig,
) -> u64 {
    match api {
        WireApi::OpenaiEmbeddings => estimate_embedding_input_tokens(body, cfg),
        _ => estimate_body_input_tokens(body, family, cfg),
    }
}

/// Extract or default the max output tokens cap for `api` and `dep`.
///
/// Embeddings produce no output tokens, so they reserve none.
pub fn output_cap(api: WireApi, body: &Map<String, Value>, dep: &Deployment) -> u64 {
    let val = match api {
        WireApi::OpenaiEmbeddings => return 0,
        WireApi::OpenaiResponses => body.get("max_output_tokens").and_then(Value::as_u64),
        WireApi::AnthropicMessages => body.get("max_tokens").and_then(Value::as_u64),
        WireApi::GenaiGenerateContent => {
            let gen_cfg = body
                .get("generationConfig")
                .or_else(|| body.get("generation_config"))
                .and_then(Value::as_object);
            gen_cfg.and_then(|g| {
                g.get("maxOutputTokens")
                    .or_else(|| g.get("max_output_tokens"))
                    .and_then(Value::as_u64)
            })
        }
        WireApi::GenaiInteractions => body
            .get("generation_config")
            .and_then(Value::as_object)
            .and_then(|g| g.get("max_output_tokens"))
            .and_then(Value::as_u64),
    };
    val.filter(|&v| v > 0).unwrap_or(dep.max_output_tokens)
}

/// Inject the reserved output token cap into the outbound request JSON body.
pub fn inject_output_cap(api: WireApi, body: &mut Map<String, Value>, dep: &Deployment) {
    let cap = output_cap(api, body, dep);
    match api {
        WireApi::OpenaiEmbeddings => {}
        WireApi::OpenaiResponses => {
            body.insert("max_output_tokens".into(), Value::from(cap));
        }
        WireApi::AnthropicMessages => {
            body.insert("max_tokens".into(), Value::from(cap));
        }
        WireApi::GenaiGenerateContent => {
            let key = if body.contains_key("generation_config") {
                "generation_config"
            } else {
                "generationConfig"
            };
            let entry = body
                .entry(key.to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(gen_cfg) = entry.as_object_mut() {
                let has_cap = gen_cfg
                    .get("maxOutputTokens")
                    .or_else(|| gen_cfg.get("max_output_tokens"))
                    .and_then(Value::as_u64)
                    .is_some_and(|v| v > 0);
                if !has_cap {
                    gen_cfg.insert("maxOutputTokens".into(), Value::from(cap));
                }
            }
        }
        WireApi::GenaiInteractions => {
            let entry = body
                .entry("generation_config".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(gen_cfg) = entry.as_object_mut() {
                gen_cfg.insert("max_output_tokens".into(), Value::from(cap));
            }
        }
    }
}

/// Token counts a provider reported, field by field.
///
/// A count is `None` when the field is missing, `null`, a string or otherwise not a
/// non-negative integer. [`UsageReport::resolve`] then falls back to the reservation for
/// that field, never to zero, so a malformed usage block cannot make a call free.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageReport {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: u64,
    pub cached_input_tokens: u64,
    /// A secondary count (for example an Anthropic cache field) was present but not a number.
    pub uncertain: bool,
    /// Lower bound for a missing input count (for example reported cache tokens).
    pub input_floor: u64,
}

impl UsageReport {
    /// Fill missing core counts from the reservation. Returns the usage to settle on and
    /// whether any part of it is estimated.
    pub fn resolve(self, reserved_input: u64, reserved_output: u64) -> (Usage, bool) {
        let estimated =
            self.input_tokens.is_none() || self.output_tokens.is_none() || self.uncertain;
        let input = self
            .input_tokens
            .unwrap_or_else(|| reserved_input.max(self.input_floor));
        let usage = Usage {
            input_tokens: input,
            output_tokens: self.output_tokens.unwrap_or(reserved_output),
            reasoning_tokens: self.reasoning_tokens,
            cached_input_tokens: self.cached_input_tokens.min(input),
        };
        (usage, estimated)
    }
}

fn count(map: Option<&Map<String, Value>>, key: &str) -> Option<u64> {
    map.and_then(|m| m.get(key)).and_then(Value::as_u64)
}

/// An optional secondary count: `(value, uncertain)`. Absent or `null` is 0; any other
/// non-number is 0 but uncertain, so the call is marked estimated.
fn optional_count(map: Option<&Map<String, Value>>, key: &str) -> (u64, bool) {
    match map.and_then(|m| m.get(key)) {
        None | Some(Value::Null) => (0, false),
        Some(v) => v.as_u64().map_or((0, true), |n| (n, false)),
    }
}

fn nested_count(map: Option<&Map<String, Value>>, outer: &str, key: &str) -> Option<u64> {
    map.and_then(|m| m.get(outer)).and_then(|d| d.get(key)).and_then(Value::as_u64)
}

/// Parse token usage from a non-streaming provider JSON response (or an Anthropic
/// `message` object). Every field is read as a number before it is used.
pub fn extract_usage(api: WireApi, data: &Value) -> UsageReport {
    match api {
        WireApi::OpenaiEmbeddings => {
            let u = data.get("usage").and_then(Value::as_object);
            UsageReport {
                input_tokens: count(u, "prompt_tokens").or_else(|| count(u, "total_tokens")),
                // Embeddings produce no output tokens.
                output_tokens: Some(0),
                ..UsageReport::default()
            }
        }
        WireApi::OpenaiResponses => {
            let u = data.get("usage").and_then(Value::as_object);
            UsageReport {
                input_tokens: count(u, "input_tokens"),
                output_tokens: count(u, "output_tokens"),
                reasoning_tokens: nested_count(u, "output_tokens_details", "reasoning_tokens").unwrap_or(0),
                cached_input_tokens: nested_count(u, "input_tokens_details", "cached_tokens").unwrap_or(0),
                ..UsageReport::default()
            }
        }
        WireApi::AnthropicMessages => {
            let u = data.get("usage").and_then(Value::as_object);
            let (cache_read, bad_read) = optional_count(u, "cache_read_input_tokens");
            let (cache_create, bad_create) = optional_count(u, "cache_creation_input_tokens");
            UsageReport {
                // An overflowing sum is not a real count: fall back to the reservation.
                input_tokens: count(u, "input_tokens")
                    .and_then(|i| i.checked_add(cache_read)?.checked_add(cache_create)),
                output_tokens: count(u, "output_tokens"),
                reasoning_tokens: 0,
                cached_input_tokens: cache_read,
                uncertain: bad_read || bad_create,
                input_floor: cache_read.saturating_add(cache_create),
            }
        }
        WireApi::GenaiGenerateContent => {
            let u = data.get("usageMetadata").and_then(Value::as_object);
            let prompt = count(u, "promptTokenCount");
            let thoughts = count(u, "thoughtsTokenCount").unwrap_or(0);
            // `candidatesTokenCount` can be absent on empty candidates; derive it from
            // `totalTokenCount` when that is present.
            let output = count(u, "candidatesTokenCount").map(|c| c.checked_add(thoughts)).unwrap_or_else(|| {
                let total = count(u, "totalTokenCount")?;
                total.checked_sub(prompt?)
            });
            UsageReport {
                input_tokens: prompt,
                output_tokens: output,
                reasoning_tokens: thoughts,
                cached_input_tokens: count(u, "cachedContentTokenCount").unwrap_or(0),
                ..UsageReport::default()
            }
        }
        WireApi::GenaiInteractions => {
            let u = data.get("usage").and_then(Value::as_object);
            let thoughts = count(u, "total_thought_tokens").unwrap_or(0);
            UsageReport {
                input_tokens: count(u, "total_input_tokens"),
                output_tokens: count(u, "total_output_tokens").and_then(|o| o.checked_add(thoughts)),
                reasoning_tokens: thoughts,
                cached_input_tokens: count(u, "total_cached_tokens").unwrap_or(0),
                ..UsageReport::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pdf_page_counter_ignores_pages_tree() {
        let sample = b"%PDF-1.4 /Type /Pages /Kids [] /Type /Page /Type /Page";
        assert_eq!(pdf_pages(sample), 2);
    }

    #[test]
    fn estimate_body_counts_text_and_skips_metadata_keys() {
        let body = json!({
            "model": "gpt-5.4",
            "input": [{"role": "user", "type": "message", "content": "Hello world!"}]
        });
        let cfg = EstimationConfig::default();
        // 12 chars / 3.5 * 1.15 = 3.94 -> 4
        assert_eq!(estimate_body_input_tokens(&body, Family::Gpt, &cfg), 4);
    }

    #[test]
    fn decode_as_file_handles_multibyte_utf8_at_byte_200() {
        let body = json!({ "input": format!("data:{}", "é".repeat(100)) });
        let cfg = EstimationConfig::default();
        assert!(estimate_body_input_tokens(&body, Family::Gpt, &cfg) > 0);
    }

    #[test]
    fn extract_usage_parses_openai_and_anthropic() {
        let oa = json!({
            "usage": {
                "input_tokens": 120,
                "output_tokens": 45,
                "input_tokens_details": {"cached_tokens": 20},
                "output_tokens_details": {"reasoning_tokens": 10}
            }
        });
        let u = extract_usage(WireApi::OpenaiResponses, &oa);
        assert_eq!(u.input_tokens, Some(120));
        assert_eq!(u.output_tokens, Some(45));
        assert_eq!(u.cached_input_tokens, 20);
        assert_eq!(u.reasoning_tokens, 10);

        let an = json!({
            "usage": {
                "input_tokens": 10,
                "cache_read_input_tokens": 90,
                "cache_creation_input_tokens": 5,
                "output_tokens": 30
            }
        });
        let u2 = extract_usage(WireApi::AnthropicMessages, &an);
        assert_eq!(u2.input_tokens, Some(105));
        assert_eq!(u2.cached_input_tokens, 90);
        assert_eq!(u2.output_tokens, Some(30));
        assert_eq!(u2.resolve(1, 1), (Usage { input_tokens: 105, output_tokens: 30, reasoning_tokens: 0, cached_input_tokens: 90 }, false));
    }

    #[test]
    fn partial_or_non_numeric_usage_falls_back_to_the_reservation_per_field() {
        // Anthropic with input but no output: output falls back to the reserved cap, not 0.
        let an = json!({"usage": {"input_tokens": 40}});
        let (u, estimated) = extract_usage(WireApi::AnthropicMessages, &an).resolve(99, 512);
        assert_eq!((u.input_tokens, u.output_tokens, estimated), (40, 512, true));
        // Non-numeric input on Responses: input falls back, output is kept.
        let oa = json!({"usage": {"input_tokens": "120", "output_tokens": 45}});
        let (u, estimated) = extract_usage(WireApi::OpenaiResponses, &oa).resolve(150, 900);
        assert_eq!((u.input_tokens, u.output_tokens, estimated), (150, 45, true));
        // Gemini without candidatesTokenCount: derived from totalTokenCount.
        let gm = json!({"usageMetadata": {"promptTokenCount": 10, "totalTokenCount": 25}});
        let (u, estimated) = extract_usage(WireApi::GenaiGenerateContent, &gm).resolve(1, 1);
        assert_eq!((u.input_tokens, u.output_tokens, estimated), (10, 15, false));
    }

    #[test]
    fn overflowing_usage_sums_fall_back_to_the_reservation() {
        let an = json!({"usage": {"input_tokens": u64::MAX, "cache_read_input_tokens": 1, "output_tokens": 5}});
        let (u, estimated) = extract_usage(WireApi::AnthropicMessages, &an).resolve(100, 200);
        assert_eq!((u.input_tokens, u.output_tokens, estimated), (100, 5, true));
        let gm = json!({"usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": u64::MAX, "thoughtsTokenCount": 1}});
        let (u, estimated) = extract_usage(WireApi::GenaiGenerateContent, &gm).resolve(100, 200);
        assert_eq!((u.output_tokens, estimated), (200, true));
        let gi = json!({"usage": {"total_input_tokens": 3, "total_output_tokens": u64::MAX, "total_thought_tokens": 1}});
        let (u, estimated) = extract_usage(WireApi::GenaiInteractions, &gi).resolve(100, 200);
        assert_eq!((u.output_tokens, estimated), (200, true));
    }

    #[test]
    fn anthropic_non_numeric_cache_fields_mark_usage_estimated() {
        // Present but not a number: counted as 0 but the call is marked estimated.
        let an = json!({"usage": {"input_tokens": 10, "cache_read_input_tokens": "90", "output_tokens": 5}});
        let (u, estimated) = extract_usage(WireApi::AnthropicMessages, &an).resolve(100, 200);
        assert_eq!((u.input_tokens, estimated), (10, true));
        // `null` cache fields are treated as absent.
        let an = json!({"usage": {"input_tokens": 10, "cache_read_input_tokens": null, "output_tokens": 5}});
        assert!(!extract_usage(WireApi::AnthropicMessages, &an).resolve(100, 200).1);
        // Missing input: the fallback is at least the reported cache tokens.
        let an = json!({"usage": {"cache_read_input_tokens": 500, "cache_creation_input_tokens": 20, "output_tokens": 5}});
        let (u, estimated) = extract_usage(WireApi::AnthropicMessages, &an).resolve(100, 200);
        assert_eq!((u.input_tokens, u.cached_input_tokens, estimated), (520, 500, true));
        let (u, _) = extract_usage(WireApi::AnthropicMessages, &an).resolve(900, 200);
        assert_eq!(u.input_tokens, 900);
    }

    #[test]
    fn embedding_estimate_counts_only_input_strings_and_token_ids() {
        let cfg = EstimationConfig::default();
        // 35 chars / 3.5 = 10 tokens; * 1.15 safety = 11.5 -> 12.
        let single = json!({"model": "m", "input": "a".repeat(35), "encoding_format": "float"});
        assert_eq!(estimate_embedding_input_tokens(&single, &cfg), 12);
        let batch = json!({"input": ["a".repeat(35), "a".repeat(35)], "dimensions": 256});
        assert_eq!(estimate_embedding_input_tokens(&batch, &cfg), 23);
        // Token-id arrays count one token per id: 10 ids * 1.15 = 11.5 -> 12.
        let ids = json!({"input": [[1, 2, 3, 4, 5], [6, 7, 8, 9, 10]]});
        assert_eq!(estimate_embedding_input_tokens(&ids, &cfg), 12);
        assert_eq!(estimate_embedding_input_tokens(&json!({}), &cfg), 0);
        assert_eq!(
            estimate_request_input_tokens(WireApi::OpenaiEmbeddings, &single, Family::Gpt, &cfg),
            12
        );
    }

    #[test]
    fn extract_usage_parses_openai_embeddings() {
        let body = json!({"object": "list", "usage": {"prompt_tokens": 321, "total_tokens": 321}});
        let u = extract_usage(WireApi::OpenaiEmbeddings, &body);
        assert_eq!(u.input_tokens, Some(321));
        assert_eq!(u.output_tokens, Some(0));
        let total_only = json!({"usage": {"total_tokens": 7}});
        assert_eq!(extract_usage(WireApi::OpenaiEmbeddings, &total_only).input_tokens, Some(7));
        // A null or string `prompt_tokens` must not shadow a numeric `total_tokens`.
        for prompt in [Value::Null, json!("812")] {
            let body = json!({"usage": {"prompt_tokens": prompt, "total_tokens": 812}});
            let (u, estimated) = extract_usage(WireApi::OpenaiEmbeddings, &body).resolve(900, 0);
            assert_eq!((u.input_tokens, estimated), (812, false));
        }
        // Both non-numeric: the reservation, marked estimated.
        let bad = json!({"usage": {"prompt_tokens": "812", "total_tokens": null}});
        assert_eq!(extract_usage(WireApi::OpenaiEmbeddings, &bad).resolve(900, 0).0.input_tokens, 900);
        // No usage block, an empty one, or a non-JSON body: no actual usage to settle on.
        for api in [
            WireApi::OpenaiEmbeddings,
            WireApi::OpenaiResponses,
            WireApi::AnthropicMessages,
            WireApi::GenaiGenerateContent,
            WireApi::GenaiInteractions,
        ] {
            for body in [json!({"object": "list", "data": []}), json!({"usage": {}, "usageMetadata": {}}), Value::Null] {
                let (u, estimated) = extract_usage(api, &body).resolve(77, 88);
                assert!(estimated, "{api:?} {body}");
                assert_eq!(u.input_tokens, 77);
            }
        }
    }
}
