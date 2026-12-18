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

/// Parse actual token usage from a non-streaming provider JSON response.
///
/// Returns `None` when the response carries no usable usage block (missing, malformed or a
/// non-JSON body). Callers must then settle on the reservation and mark usage estimated,
/// never on zero tokens, or the call would bypass the quota and be recorded as free.
pub fn extract_usage(api: WireApi, data: &Value) -> Option<Usage> {
    let (block, key) = match api {
        WireApi::OpenaiResponses | WireApi::AnthropicMessages => ("usage", "input_tokens"),
        WireApi::GenaiGenerateContent => ("usageMetadata", "promptTokenCount"),
        WireApi::GenaiInteractions => ("usage", "total_input_tokens"),
        WireApi::OpenaiEmbeddings => ("usage", "prompt_tokens"),
    };
    let usage = data.get(block).and_then(Value::as_object)?;
    let has_count = usage.get(key).is_some_and(Value::is_u64)
        || (api == WireApi::OpenaiEmbeddings && usage.get("total_tokens").is_some_and(Value::is_u64));
    has_count.then(|| parse_usage(api, data))
}

fn parse_usage(api: WireApi, data: &Value) -> Usage {
    match api {
        WireApi::OpenaiEmbeddings => {
            let u = data.get("usage").and_then(Value::as_object);
            let input = u
                .and_then(|m| m.get("prompt_tokens").or_else(|| m.get("total_tokens")))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            Usage {
                input_tokens: input,
                ..Usage::default()
            }
        }
        WireApi::OpenaiResponses => {
            let u = data.get("usage").and_then(Value::as_object);
            Usage {
                input_tokens: u.and_then(|m| m.get("input_tokens")).and_then(Value::as_u64).unwrap_or(0),
                output_tokens: u.and_then(|m| m.get("output_tokens")).and_then(Value::as_u64).unwrap_or(0),
                reasoning_tokens: u
                    .and_then(|m| m.get("output_tokens_details"))
                    .and_then(|d| d.get("reasoning_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                cached_input_tokens: u
                    .and_then(|m| m.get("input_tokens_details"))
                    .and_then(|d| d.get("cached_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            }
        }
        WireApi::AnthropicMessages => {
            let u = data.get("usage").and_then(Value::as_object);
            let input = u.and_then(|m| m.get("input_tokens")).and_then(Value::as_u64).unwrap_or(0);
            let cache_read = u
                .and_then(|m| m.get("cache_read_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_create = u
                .and_then(|m| m.get("cache_creation_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            Usage {
                input_tokens: input + cache_read + cache_create,
                output_tokens: u.and_then(|m| m.get("output_tokens")).and_then(Value::as_u64).unwrap_or(0),
                reasoning_tokens: 0,
                cached_input_tokens: cache_read,
            }
        }
        WireApi::GenaiGenerateContent => {
            let u = data.get("usageMetadata").and_then(Value::as_object);
            let thoughts = u
                .and_then(|m| m.get("thoughtsTokenCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let candidates = u
                .and_then(|m| m.get("candidatesTokenCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            Usage {
                input_tokens: u
                    .and_then(|m| m.get("promptTokenCount"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                output_tokens: candidates + thoughts,
                reasoning_tokens: thoughts,
                cached_input_tokens: u
                    .and_then(|m| m.get("cachedContentTokenCount"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            }
        }
        WireApi::GenaiInteractions => {
            let u = data.get("usage").and_then(Value::as_object);
            let thoughts = u
                .and_then(|m| m.get("total_thought_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = u
                .and_then(|m| m.get("total_output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            Usage {
                input_tokens: u
                    .and_then(|m| m.get("total_input_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                output_tokens: output + thoughts,
                reasoning_tokens: thoughts,
                cached_input_tokens: u
                    .and_then(|m| m.get("total_cached_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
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
        let u = extract_usage(WireApi::OpenaiResponses, &oa).unwrap();
        assert_eq!(u.input_tokens, 120);
        assert_eq!(u.output_tokens, 45);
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
        let u2 = extract_usage(WireApi::AnthropicMessages, &an).unwrap();
        assert_eq!(u2.input_tokens, 105);
        assert_eq!(u2.cached_input_tokens, 90);
        assert_eq!(u2.output_tokens, 30);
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
        let u = extract_usage(WireApi::OpenaiEmbeddings, &body).unwrap();
        assert_eq!(u.input_tokens, 321);
        assert_eq!(u.output_tokens, 0);
        let total_only = json!({"usage": {"total_tokens": 7}});
        assert_eq!(extract_usage(WireApi::OpenaiEmbeddings, &total_only).unwrap().input_tokens, 7);
        // No usage block, an empty one, or a non-JSON body: no actual usage to settle on.
        for api in [
            WireApi::OpenaiEmbeddings,
            WireApi::OpenaiResponses,
            WireApi::AnthropicMessages,
            WireApi::GenaiGenerateContent,
            WireApi::GenaiInteractions,
        ] {
            assert_eq!(extract_usage(api, &json!({"object": "list", "data": []})), None);
            assert_eq!(extract_usage(api, &json!({"usage": {}, "usageMetadata": {}})), None);
            assert_eq!(extract_usage(api, &Value::Null), None);
        }
    }
}
