//! AI configuration: models, escalation thresholds, auto-unsubscribe criteria and budget.
//! Stored as `ai.*` rows in the SQLite `settings` table; secrets stay in the Keychain.

use crate::config::{DEFAULT_ANALYST_MODEL, DEFAULT_JEV_MODEL};
use crate::store::Store;
use anyhow::{bail, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct AiConfig {
    /// Jev slug for typed decisions (runs on every sender).
    pub jev_model: String,
    /// Cheap generative model for escalations; `None` = disabled.
    pub analyst_model: Option<String>,
    /// Escalate when Jev's category probability is below this.
    pub escalate_min_prob: f64,
    /// Escalate when the top-2 category probabilities are closer than this.
    pub escalate_min_margin: f64,
    /// Escalate when "relevant" falls strictly inside (lo, hi).
    pub relevant_band_lo: f64,
    pub relevant_band_hi: f64,
    /// Hard stop for one `classify` run, in USD.
    pub max_cost_per_run: f64,
    /// Level-2 auto-unsubscribe criteria (docs/SCOPE.md §4c).
    pub auto_min_prob: f64,
    pub auto_max_relevant: f64,
    pub auto_min_salesiness: f64,
    pub auto_min_messages: u32,
    pub auto_unopened_days: u32,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            jev_model: DEFAULT_JEV_MODEL.into(),
            analyst_model: Some(DEFAULT_ANALYST_MODEL.into()),
            escalate_min_prob: 0.60,
            escalate_min_margin: 0.20,
            relevant_band_lo: 0.35,
            relevant_band_hi: 0.65,
            max_cost_per_run: 0.50,
            auto_min_prob: 0.90,
            auto_max_relevant: 0.10,
            auto_min_salesiness: 2.0,
            auto_min_messages: 5,
            auto_unopened_days: 90,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Model,
    OptionalModel,
    Prob,
    Salesiness,
    Usd,
    Count,
}

pub struct Field {
    pub key: &'static str,
    pub help: &'static str,
    kind: Kind,
}

/// Every configurable key, in display order. Keys are stored as `ai.<key>`.
pub const FIELDS: &[Field] = &[
    Field { key: "jev_model", help: "Jev slug for typed decisions on every sender", kind: Kind::Model },
    Field { key: "analyst_model", help: "Cheap chat model used only when Jev is unsure (\"none\" to disable)", kind: Kind::OptionalModel },
    Field { key: "escalate_min_prob", help: "Escalate if Jev's category probability is below this (0–1)", kind: Kind::Prob },
    Field { key: "escalate_min_margin", help: "Escalate if top-2 categories are closer than this (0–1)", kind: Kind::Prob },
    Field { key: "relevant_band_lo", help: "Escalate if 'relevant' is between lo…", kind: Kind::Prob },
    Field { key: "relevant_band_hi", help: "…and hi (undecided zone, 0–1)", kind: Kind::Prob },
    Field { key: "max_cost_per_run", help: "Stop a classify run after this much spend (USD)", kind: Kind::Usd },
    Field { key: "auto_min_prob", help: "Auto-unsubscribe: min 'marketing' probability (0–1)", kind: Kind::Prob },
    Field { key: "auto_max_relevant", help: "Auto-unsubscribe: max 'relevant' score (0–1)", kind: Kind::Prob },
    Field { key: "auto_min_salesiness", help: "Auto-unsubscribe: min salesiness (0–3)", kind: Kind::Salesiness },
    Field { key: "auto_min_messages", help: "Auto-unsubscribe: min emails from the sender", kind: Kind::Count },
    Field { key: "auto_unopened_days", help: "Auto-unsubscribe: none opened in this many days", kind: Kind::Count },
];

pub fn field(key: &str) -> Option<&'static Field> {
    let k = key.strip_prefix("ai.").unwrap_or(key);
    FIELDS.iter().find(|f| f.key == k)
}

fn storage_key(key: &str) -> String {
    format!("ai.{key}")
}

/// Validate and normalize a user-entered value for `key`.
pub fn validate(key: &str, raw: &str) -> Result<String> {
    let Some(f) = field(key) else {
        bail!("Unknown AI setting \"{key}\". Run `macsweep ai show` to list them.");
    };
    let v = raw.trim();
    let num = || -> Result<f64> {
        v.parse::<f64>().map_err(|_| anyhow::anyhow!("{} expects a number, got \"{v}\"", f.key))
    };
    Ok(match f.kind {
        Kind::Model | Kind::OptionalModel => {
            if matches!(f.kind, Kind::OptionalModel) && v.eq_ignore_ascii_case("none") {
                "none".into()
            } else if v.contains('/') && !v.contains(char::is_whitespace) {
                v.to_string()
            } else {
                bail!("{} expects an OpenRouter slug like \"vendor/model\", got \"{v}\"", f.key)
            }
        }
        Kind::Prob => {
            let x = num()?;
            if !(0.0..=1.0).contains(&x) {
                bail!("{} must be between 0 and 1", f.key);
            }
            x.to_string()
        }
        Kind::Salesiness => {
            let x = num()?;
            if !(0.0..=3.0).contains(&x) {
                bail!("{} must be between 0 and 3", f.key);
            }
            x.to_string()
        }
        Kind::Usd => {
            let x = num()?;
            if !(0.0..=100.0).contains(&x) {
                bail!("{} must be between 0 and 100 USD", f.key);
            }
            x.to_string()
        }
        Kind::Count => v
            .parse::<u32>()
            .map_err(|_| anyhow::anyhow!("{} expects a whole number, got \"{v}\"", f.key))?
            .to_string(),
    })
}

impl AiConfig {
    pub fn load(store: &Store) -> Result<Self> {
        let mut c = Self::default();
        for f in FIELDS {
            if let Some(v) = store.get_setting(&storage_key(f.key))? {
                // Ignore stale/invalid stored values rather than failing the app.
                if let Ok(v) = validate(f.key, &v) {
                    c.apply(f.key, &v);
                }
            }
        }
        if c.relevant_band_lo > c.relevant_band_hi {
            std::mem::swap(&mut c.relevant_band_lo, &mut c.relevant_band_hi);
        }
        Ok(c)
    }

    fn apply(&mut self, key: &str, v: &str) {
        let f = || v.parse::<f64>().unwrap_or_default();
        let u = || v.parse::<u32>().unwrap_or_default();
        match key {
            "jev_model" => self.jev_model = v.into(),
            "analyst_model" => self.analyst_model = (v != "none").then(|| v.to_string()),
            "escalate_min_prob" => self.escalate_min_prob = f(),
            "escalate_min_margin" => self.escalate_min_margin = f(),
            "relevant_band_lo" => self.relevant_band_lo = f(),
            "relevant_band_hi" => self.relevant_band_hi = f(),
            "max_cost_per_run" => self.max_cost_per_run = f(),
            "auto_min_prob" => self.auto_min_prob = f(),
            "auto_max_relevant" => self.auto_max_relevant = f(),
            "auto_min_salesiness" => self.auto_min_salesiness = f(),
            "auto_min_messages" => self.auto_min_messages = u(),
            "auto_unopened_days" => self.auto_unopened_days = u(),
            _ => {}
        }
    }

    /// Current value of `key` as a display string.
    pub fn get(&self, key: &str) -> String {
        match key {
            "jev_model" => self.jev_model.clone(),
            "analyst_model" => self.analyst_model.clone().unwrap_or_else(|| "none".into()),
            "escalate_min_prob" => self.escalate_min_prob.to_string(),
            "escalate_min_margin" => self.escalate_min_margin.to_string(),
            "relevant_band_lo" => self.relevant_band_lo.to_string(),
            "relevant_band_hi" => self.relevant_band_hi.to_string(),
            "max_cost_per_run" => self.max_cost_per_run.to_string(),
            "auto_min_prob" => self.auto_min_prob.to_string(),
            "auto_max_relevant" => self.auto_max_relevant.to_string(),
            "auto_min_salesiness" => self.auto_min_salesiness.to_string(),
            "auto_min_messages" => self.auto_min_messages.to_string(),
            "auto_unopened_days" => self.auto_unopened_days.to_string(),
            _ => String::new(),
        }
    }

    pub fn is_default(&self, key: &str) -> bool {
        self.get(key) == Self::default().get(key)
    }

    /// Validate, persist and apply one setting.
    pub fn set(store: &Store, key: &str, raw: &str) -> Result<String> {
        let f = field(key).ok_or_else(|| anyhow::anyhow!("Unknown AI setting \"{key}\""))?;
        let v = validate(f.key, raw)?;
        store.set_setting(&storage_key(f.key), &v)?;
        Ok(v)
    }

    /// Reset one key (or all with `None`) to its default.
    pub fn reset(store: &Store, key: Option<&str>) -> Result<()> {
        let d = Self::default();
        match key {
            Some(k) => {
                let f = field(k).ok_or_else(|| anyhow::anyhow!("Unknown AI setting \"{k}\""))?;
                store.set_setting(&storage_key(f.key), &d.get(f.key))
            }
            None => {
                for f in FIELDS {
                    store.set_setting(&storage_key(f.key), &d.get(f.key))?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_round_trip_through_store() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(AiConfig::load(&s).unwrap(), AiConfig::default());
        AiConfig::set(&s, "analyst_model", "none").unwrap();
        AiConfig::set(&s, "ai.max_cost_per_run", "0.25").unwrap();
        AiConfig::set(&s, "auto_min_messages", "8").unwrap();
        let c = AiConfig::load(&s).unwrap();
        assert_eq!(c.analyst_model, None);
        assert_eq!(c.max_cost_per_run, 0.25);
        assert_eq!(c.auto_min_messages, 8);
        assert!(!c.is_default("max_cost_per_run"));
        AiConfig::reset(&s, None).unwrap();
        assert_eq!(AiConfig::load(&s).unwrap(), AiConfig::default());
    }

    #[test]
    fn validation_rejects_bad_values() {
        assert!(validate("escalate_min_prob", "1.5").is_err());
        assert!(validate("auto_min_salesiness", "4").is_err());
        assert!(validate("auto_min_messages", "2.5").is_err());
        assert!(validate("jev_model", "jev").is_err());
        assert!(validate("jev_model", "none").is_err(), "jev can't be disabled");
        assert_eq!(validate("analyst_model", "NONE").unwrap(), "none");
        assert_eq!(validate("jev_model", " typesafe/jev-1.14 ").unwrap(), "typesafe/jev-1.14");
        assert!(validate("nope", "1").is_err());
    }

    #[test]
    fn legacy_and_inverted_values_are_tolerated() {
        let s = Store::open_in_memory().unwrap();
        s.set_setting("ai.relevant_band_lo", "0.8").unwrap();
        s.set_setting("ai.relevant_band_hi", "0.2").unwrap();
        s.set_setting("ai.escalate_min_prob", "garbage").unwrap();
        let c = AiConfig::load(&s).unwrap();
        assert_eq!((c.relevant_band_lo, c.relevant_band_hi), (0.2, 0.8));
        assert_eq!(c.escalate_min_prob, 0.60);
    }
}
