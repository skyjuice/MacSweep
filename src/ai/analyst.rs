//! The cheap generative "analyst" model (OpenRouter chat completions). Called only when
//! Jev is unsure, refuses, or a task needs reasoning/prose. Never used for safety gates.

use super::openrouter::{base_url, http, json_or_error, with_app_headers};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};

pub struct AnalystClient {
    key: String,
    pub model: String,
    http: reqwest::blocking::Client,
}

#[derive(Debug, Clone)]
pub struct Completion {
    pub json: Value,
    pub cost: f64,
}

/// Extract the first top-level JSON object from model text (tolerates ``` fences / prose).
pub fn extract_json_object(text: &str) -> Option<Value> {
    let start = text.find('{')?;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in text[start..].char_indices() {
        if in_str {
            match (esc, ch) {
                (true, _) => esc = false,
                (false, '\\') => esc = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return serde_json::from_str(&text[start..start + i + 1]).ok();
                }
            }
            _ => {}
        }
    }
    None
}

/// Message text from an OpenAI-style choice: `content` as a string or as an array of parts.
pub fn message_text(v: &Value) -> String {
    let msg = v.pointer("/choices/0/message");
    match msg.and_then(|m| m.get("content")) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// Why a 200 response carried no usable text (finish reason, embedded error, reasoning-only).
pub fn empty_reply_diagnosis(v: &Value) -> String {
    let mut parts = vec![];
    if let Some(e) = v.pointer("/error/message").or_else(|| v.pointer("/choices/0/error/message")) {
        parts.push(format!("provider error: {}", e.as_str().unwrap_or("?")));
    }
    if let Some(f) = v.pointer("/choices/0/finish_reason").and_then(Value::as_str) {
        parts.push(format!("finish_reason={f}"));
    }
    if let Some(f) = v.pointer("/choices/0/native_finish_reason").and_then(Value::as_str) {
        parts.push(format!("native={f}"));
    }
    if v.pointer("/choices/0/message/reasoning").map(|r| !r.is_null()).unwrap_or(false) {
        parts.push("model spent its output on reasoning".into());
    }
    if let Some(m) = v.get("model").and_then(Value::as_str) {
        parts.push(format!("served by {m}"));
    }
    if v.get("choices").and_then(Value::as_array).map(|c| c.is_empty()).unwrap_or(true) {
        parts.push("no choices returned".into());
    }
    if parts.is_empty() { "empty reply".into() } else { parts.join(", ") }
}

impl AnalystClient {
    pub fn new(key: impl Into<String>, model: impl Into<String>) -> Self {
        Self { key: key.into(), model: model.into(), http: http() }
    }

    pub fn complete_json(&self, system: &str, user: &str, max_tokens: u32) -> Result<Completion> {
        let body = json!({
            "model": self.model,
            "temperature": 0,
            "max_tokens": max_tokens,
            "messages": [ { "role": "system", "content": system }, { "role": "user", "content": user } ],
            "usage": { "include": true }
        });
        let resp = with_app_headers(self.http.post(format!("{}/api/v1/chat/completions", base_url())), &self.key)
            .json(&body)
            .send()?;
        let v = json_or_error(resp)?;
        let cost = v.pointer("/usage/cost").and_then(Value::as_f64).unwrap_or(0.0);
        let text = message_text(&v);
        if text.trim().is_empty() {
            // Some models put the answer in `reasoning` when content is empty; try that first.
            if let Some(j) = v.pointer("/choices/0/message/reasoning").and_then(Value::as_str).and_then(extract_json_object) {
                return Ok(Completion { json: j, cost });
            }
            return Err(anyhow!("{} returned an empty reply ({})", self.model, empty_reply_diagnosis(&v)));
        }
        let json = extract_json_object(&text).ok_or_else(|| {
            anyhow!("{} replied without JSON: {}", self.model, text.chars().take(160).collect::<String>())
        })?;
        Ok(Completion { json, cost })
    }

    pub fn ping(&self) -> Result<Completion> {
        self.complete_json("Reply with JSON only.", "Return {\"ok\": true}", 200)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_string_and_array_content_and_diagnoses_empty() {
        let v = json!({"choices":[{"message":{"content":"{\"a\":1}"}}]});
        assert_eq!(message_text(&v), "{\"a\":1}");
        let v = json!({"choices":[{"message":{"content":[{"type":"text","text":"{\"a\":"},{"type":"text","text":"2}"}]}}]});
        assert_eq!(extract_json_object(&message_text(&v)).unwrap()["a"], 2);
        let v = json!({"model":"x/y","choices":[{"finish_reason":"length","message":{"content":null,"reasoning":"thinking..."}}]});
        let d = empty_reply_diagnosis(&v);
        assert!(d.contains("finish_reason=length") && d.contains("reasoning") && d.contains("x/y"), "{d}");
    }

    #[test]
    fn extracts_fenced_json() {
        let t = "Sure!\n```json\n{\"category\":\"marketing\",\"reason\":\"says \\\"sale\\\" {x}\"}\n```";
        let v = extract_json_object(t).unwrap();
        assert_eq!(v["category"], "marketing");
        assert!(extract_json_object("no json").is_none());
    }
}
