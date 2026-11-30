//! Shared OpenRouter HTTP plumbing and API-key verification.

use crate::config::OPENROUTER_BASE;
use anyhow::{anyhow, Result};
use reqwest::blocking::{Client, Response};
use serde_json::Value;
use std::time::Duration;

pub fn http() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("MacSweep/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("reqwest client")
}

pub fn base_url() -> String {
    std::env::var("MACSWEEP_OPENROUTER_BASE").unwrap_or_else(|_| OPENROUTER_BASE.to_string())
}

/// Auth + a generic app title (no user or machine data).
pub fn with_app_headers(rb: reqwest::blocking::RequestBuilder, key: &str) -> reqwest::blocking::RequestBuilder {
    rb.bearer_auth(key).header("X-Title", "MacSweep")
}

/// Turn a non-2xx response into a readable error using OpenRouter's `{error:{code,message}}`.
pub fn json_or_error(resp: Response) -> Result<Value> {
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(body);
    }
    let msg = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| text.chars().take(300).collect());
    let hint = match status.as_u16() {
        401 => " (API key invalid or revoked)",
        402 => " (out of OpenRouter credit, top up at openrouter.ai/settings/credits)",
        403 => " (request blocked by moderation or key restrictions)",
        404 => " (model slug not found, check Settings → AI models)",
        429 => " (rate limited, try again shortly)",
        502 | 503 => " (model provider is down, try again later)",
        _ => "",
    };
    Err(anyhow!("OpenRouter {status}: {msg}{hint}"))
}

#[derive(Debug, Clone)]
pub struct KeyInfo {
    pub label: Option<String>,
    pub usage: Option<f64>,
    pub limit: Option<f64>,
    pub limit_remaining: Option<f64>,
    pub is_free_tier: Option<bool>,
}

impl KeyInfo {
    pub fn summary(&self) -> String {
        let mut parts = vec![];
        if let Some(l) = &self.label {
            parts.push(format!("key \"{l}\""));
        }
        if let Some(u) = self.usage {
            parts.push(format!("used ${u:.4}"));
        }
        match (self.limit, self.limit_remaining) {
            (Some(l), Some(r)) => parts.push(format!("limit ${l:.2}, ${r:.2} left")),
            (None, _) => parts.push("no spend limit".into()),
            _ => {}
        }
        if self.is_free_tier == Some(true) {
            parts.push("free tier: add credit for reliable use".into());
        }
        parts.join(" · ")
    }
}

/// `GET /api/v1/key`: validates the key without spending anything.
pub fn verify_key(key: &str) -> Result<KeyInfo> {
    let resp = with_app_headers(http().get(format!("{}/api/v1/key", base_url())), key).send()?;
    let v = json_or_error(resp)?;
    let d = v.get("data").unwrap_or(&v);
    Ok(KeyInfo {
        label: d.get("label").and_then(Value::as_str).map(str::to_string),
        usage: d.get("usage").and_then(Value::as_f64),
        limit: d.get("limit").and_then(Value::as_f64),
        limit_remaining: d.get("limit_remaining").and_then(Value::as_f64),
        is_free_tier: d.get("is_free_tier").and_then(Value::as_bool),
    })
}
