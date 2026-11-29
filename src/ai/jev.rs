//! Jev via OpenRouter's Decisions API (`POST /api/alpha/decisions`): typed answers
//! (`choice`, `noul`, `score`) instead of free text.

use super::openrouter::{base_url, http, json_or_error, with_app_headers};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Choice { choice: String, probabilities: HashMap<String, f64>, confidence: Option<f64> },
    Noul { value: f64, confidence: Option<f64> },
    Score { value: f64, probabilities: HashMap<String, f64> },
    /// Provider declined this question. Treat as "not answered", never as safe.
    Refusal,
}

impl Answer {
    /// Highest minus second-highest probability (1.0 when there's only one option).
    pub fn margin(&self) -> Option<f64> {
        let Answer::Choice { probabilities, .. } = self else { return None };
        let mut p: Vec<f64> = probabilities.values().copied().collect();
        p.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        Some(p.first().copied().unwrap_or(0.0) - p.get(1).copied().unwrap_or(0.0))
    }

    pub fn choice_prob(&self) -> Option<f64> {
        let Answer::Choice { choice, probabilities, confidence } = self else { return None };
        probabilities.get(choice).copied().or(*confidence)
    }
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub answers: HashMap<String, Answer>,
    pub cost: f64,
    pub raw: Value,
}

fn f64_map(v: Option<&Value>) -> HashMap<String, f64> {
    v.and_then(Value::as_object)
        .map(|o| o.iter().filter_map(|(k, v)| v.as_f64().map(|f| (k.clone(), f))).collect())
        .unwrap_or_default()
}

/// Parse the `answers` object leniently; unknown shapes are dropped (= unanswered).
pub fn parse_answers(v: &Value) -> HashMap<String, Answer> {
    let mut out = HashMap::new();
    let Some(answers) = v.get("answers").and_then(Value::as_object) else { return out };
    for (key, a) in answers {
        let conf = a.get("confidence").and_then(Value::as_f64);
        let parsed = match a.get("type").and_then(Value::as_str) {
            Some("refusal") => Some(Answer::Refusal),
            Some("choice") => a.get("choice").and_then(Value::as_str).map(|c| Answer::Choice {
                choice: c.to_string(),
                probabilities: f64_map(a.get("probabilities")),
                confidence: conf,
            }),
            Some("noul") => a.get("noul").and_then(Value::as_f64).map(|n| Answer::Noul { value: n, confidence: conf }),
            Some("score") => a
                .get("score")
                .and_then(Value::as_f64)
                .map(|s| Answer::Score { value: s, probabilities: f64_map(a.get("probabilities")) }),
            _ => None,
        };
        if let Some(p) = parsed {
            out.insert(key.clone(), p);
        }
    }
    out
}

pub struct JevClient {
    key: String,
    pub model: String,
    http: reqwest::blocking::Client,
}

impl JevClient {
    pub fn new(key: impl Into<String>, model: impl Into<String>) -> Self {
        Self { key: key.into(), model: model.into(), http: http() }
    }

    pub fn request_body(&self, state: &str, questions: &Value, session_id: Option<&str>) -> Value {
        let mut body = json!({ "model": self.model, "state": state, "questions": questions });
        if let Some(s) = session_id {
            body["session_id"] = json!(s);
        }
        body
    }

    pub fn decide(&self, state: &str, questions: &Value, session_id: Option<&str>) -> Result<Decision> {
        let body = self.request_body(state, questions, session_id);
        let resp = with_app_headers(self.http.post(format!("{}/api/alpha/decisions", base_url())), &self.key)
            .json(&body)
            .send()?;
        let raw = json_or_error(resp)?;
        let cost = raw.pointer("/usage/cost").and_then(Value::as_f64).unwrap_or(0.0);
        Ok(Decision { answers: parse_answers(&raw), cost, raw })
    }

    /// Cheapest possible end-to-end check for onboarding/doctor.
    pub fn ping(&self) -> Result<Decision> {
        self.decide(
            "Subject: 50% off everything this weekend only! Shop now.",
            &json!({ "promo": { "type": "noul", "instructions": "Is this a promotional sales email?" } }),
            Some("macsweep-ping"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_answer_types() {
        let v = json!({
            "answers": {
                "category": { "type": "choice", "choice": "marketing",
                              "probabilities": { "marketing": 0.82, "newsletter": 0.12, "social": 0.06 },
                              "confidence": 0.9 },
                "relevant": { "type": "noul", "noul": 0.07, "confidence": 0.8 },
                "salesiness": { "type": "score", "score": 2.6, "probabilities": { "0": 0.0, "3": 0.7 } },
                "other": { "type": "refusal" },
                "weird": { "type": "box" }
            },
            "usage": { "cost": 0.0000321 }
        });
        let a = parse_answers(&v);
        assert_eq!(a.len(), 4);
        assert!((a["category"].choice_prob().unwrap() - 0.82).abs() < 1e-9);
        assert!((a["category"].margin().unwrap() - 0.70).abs() < 1e-9);
        assert_eq!(a["relevant"], Answer::Noul { value: 0.07, confidence: Some(0.8) });
        assert!(matches!(a["salesiness"], Answer::Score { value, .. } if (value - 2.6).abs() < 1e-9));
        assert_eq!(a["other"], Answer::Refusal);
    }
}
