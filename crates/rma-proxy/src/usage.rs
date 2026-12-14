//! Reading the API's own `usage` figures from a response as it streams through.

use serde_json::Value;

/// Largest non-streaming body kept to read `usage` from (the body itself is streamed on
/// regardless).
const MAX_JSON_BYTES: usize = 8 << 20;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl Usage {
    fn merge(&mut self, u: &Value) {
        let get = |k: &str| u.get(k).and_then(Value::as_u64);
        // message_delta carries cumulative counts: take the largest seen.
        if let Some(v) = get("input_tokens") {
            self.input = self.input.max(v);
        }
        if let Some(v) = get("cache_creation_input_tokens") {
            self.cache_creation = self.cache_creation.max(v);
        }
        if let Some(v) = get("cache_read_input_tokens") {
            self.cache_read = self.cache_read.max(v);
        }
        if let Some(v) = get("output_tokens") {
            self.output = self.output.max(v);
        }
    }
}

/// Fed with response chunks in order; never alters them.
#[derive(Debug, Default)]
pub struct UsageTap {
    sse: bool,
    line: Vec<u8>,
    json: Vec<u8>,
    overflow: bool,
    pub usage: Usage,
}

impl UsageTap {
    pub fn new(content_type: Option<&str>) -> Self {
        Self {
            sse: content_type.is_some_and(|c| c.starts_with("text/event-stream")),
            ..Default::default()
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) {
        if !self.sse {
            if self.json.len() + chunk.len() <= MAX_JSON_BYTES {
                self.json.extend_from_slice(chunk);
            } else {
                self.overflow = true;
            }
            return;
        }
        for &b in chunk {
            if b == b'\n' {
                let line = std::mem::take(&mut self.line);
                self.sse_line(&line);
            } else {
                self.line.push(b);
            }
        }
    }

    fn sse_line(&mut self, line: &[u8]) {
        let Some(data) = line.strip_prefix(b"data:") else {
            return;
        };
        let Ok(v) = serde_json::from_slice::<Value>(data.trim_ascii()) else {
            return;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(u) = v.pointer("/message/usage") {
                    self.usage.merge(u);
                }
            }
            Some("message_delta") => {
                if let Some(u) = v.get("usage") {
                    self.usage.merge(u);
                }
            }
            _ => {}
        }
    }

    pub fn finish(mut self) -> Usage {
        if self.sse {
            let line = std::mem::take(&mut self.line);
            self.sse_line(&line);
        } else if !self.overflow {
            if let Ok(v) = serde_json::from_slice::<Value>(&self.json) {
                if let Some(u) = v.get("usage") {
                    self.usage.merge(u);
                }
            }
        }
        self.usage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_usage_split_across_chunks() {
        let stream = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"cache_creation_input_tokens\":300,\"cache_read_input_tokens\":4000,\"output_tokens\":1}}}\n\n\
                      event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hi\"}}\n\n\
                      event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":57}}\n\n";
        let mut t = UsageTap::new(Some("text/event-stream; charset=utf-8"));
        for c in stream.as_bytes().chunks(7) {
            t.feed(c);
        }
        assert_eq!(
            t.finish(),
            Usage {
                input: 12,
                cache_creation: 300,
                cache_read: 4000,
                output: 57
            }
        );
    }

    #[test]
    fn json_usage() {
        let mut t = UsageTap::new(Some("application/json"));
        t.feed(br#"{"id":"m","usage":{"input_tokens":5,"output_tokens":9}}"#);
        let u = t.finish();
        assert_eq!((u.input, u.output), (5, 9));
        let mut t = UsageTap::new(Some("application/json"));
        t.feed(b"not json");
        assert_eq!(t.finish(), Usage::default());
    }
}
