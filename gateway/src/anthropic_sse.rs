//! Anthropic Messages usage from streamed events, independent of chunk boundaries.

use serde_json::Value;

use crate::config::WireApi;
use crate::estimate::extract_usage;
use crate::tracking::Usage;

const MAX_EVENT_LINE_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct AnthropicSseUsage {
    line: Vec<u8>,
    oversized: bool,
    input: Option<Usage>,
    output: Option<u64>,
    complete: bool,
}

impl AnthropicSseUsage {
    pub(crate) fn feed(&mut self, chunk: &[u8]) {
        if self.complete {
            return;
        }
        for &byte in chunk {
            if byte == b'\n' {
                if !self.oversized {
                    self.read_line();
                }
                self.line.clear();
                self.oversized = false;
            } else if !self.oversized {
                if self.line.len() == MAX_EVENT_LINE_BYTES {
                    self.oversized = true;
                } else {
                    self.line.push(byte);
                }
            }
        }
    }

    fn read_line(&mut self) {
        let Some(data) = self.line.strip_prefix(b"data:") else {
            return;
        };
        let Ok(event) = serde_json::from_slice::<Value>(data) else {
            return;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") if event["message"]["usage"]["input_tokens"].is_u64() => {
                let report = extract_usage(WireApi::AnthropicMessages, &event["message"]);
                // An uncertain report (non-numeric cache field) settles on the reservation.
                self.input = report.input_tokens.filter(|_| !report.uncertain).map(|input_tokens| Usage {
                    input_tokens,
                    output_tokens: 0,
                    reasoning_tokens: 0,
                    cached_input_tokens: report.cached_input_tokens.min(input_tokens),
                });
            }
            Some("message_delta") => {
                if let Some(output) = event["usage"]["output_tokens"].as_u64() {
                    self.output = Some(output);
                }
            }
            Some("message_stop") => self.complete = true,
            _ => {}
        }
    }

    pub(crate) fn actual(&self) -> Option<Usage> {
        if !self.complete {
            return None;
        }
        Some(Usage {
            output_tokens: self.output?,
            ..self.input?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_input_and_final_output_across_chunks() {
        let mut usage = AnthropicSseUsage::default();
        usage.feed(b"event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_");
        usage.feed(b"tokens\":20,\"cache_read_input_tokens\":3}}}\r\n\r\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n");
        usage.feed(b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n");
        assert!(usage.actual().is_none());
        usage.feed(b"data: {\"type\":\"message_stop\"}\n\n");
        assert_eq!(
            usage.actual(),
            Some(Usage {
                input_tokens: 23,
                output_tokens: 7,
                cached_input_tokens: 3,
                ..Usage::default()
            })
        );
    }

    #[test]
    fn skips_oversized_content_and_resumes_at_the_next_line() {
        let mut usage = AnthropicSseUsage::default();
        usage.feed(
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":2}}}\n",
        );
        usage.feed(&vec![b'x'; MAX_EVENT_LINE_BYTES + 1]);
        usage.feed(b"\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":0}}\ndata: {\"type\":\"message_stop\"}\n");
        assert_eq!(usage.actual().unwrap().output_tokens, 0);
    }
}
