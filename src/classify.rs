//! Sender classification: Jev first (typed, nearly free), escalating to the analyst model
//! only when Jev is unsure. Deterministic locks and safety always win over either model.

use crate::ai::analyst::AnalystClient;
use crate::ai::config::AiConfig;
use crate::ai::jev::{Answer, Decision, JevClient};
use crate::mail::parse::truncate_chars;
use crate::scan::aggregate;
use crate::store::{Sender, SenderStats, Store, VerdictRow};
use crate::unsub::UnsubMethod;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

pub const CATEGORIES: &[(&str, &str)] = &[
    ("marketing", "Sales, promotions, discounts, product pushes, 'deals for you'"),
    ("newsletter", "Editorial or content digests (articles, updates the user may read)"),
    ("transactional", "Receipts, OTP/verification codes, shipping, bank, bills, account security"),
    ("social", "Notifications from social apps and communities"),
    ("personal", "A real person writing directly, or a thread the user takes part in"),
    ("spam_suspect", "Unsolicited, deceptive, or of unknown/untrustworthy origin"),
];

pub fn fmt_date(ts: i64) -> String {
    DateTime::<Utc>::from_timestamp(ts, 0).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_else(|| "?".into())
}

/// The `state` Jev and the analyst both see. Subjects + snippet + stats only, never full bodies.
pub fn build_state(s: &SenderStats, subjects: &[String]) -> String {
    let name = s.display_name.as_deref().unwrap_or("");
    let mut out = format!(
        "Sender: {name} <{}> (domain {})\nGmail tab: {}\n\
         Stats: {} emails in inbox; opened {} ({:.0}%); last opened email dated {}; \
         user replied {} times; starred {}; user has written to this address: {}\n\
         Unsubscribe mechanism: {}\nRecent subjects:\n",
        s.address,
        s.domain,
        s.gmail_category.as_deref().unwrap_or("unknown"),
        s.msg_count,
        s.msg_count - s.unread_count,
        s.read_rate * 100.0,
        s.last_opened.map(fmt_date).unwrap_or_else(|| "never".into()),
        s.replied_count,
        s.flagged_count,
        if s.you_wrote_to { "yes" } else { "no" },
        UnsubMethod::parse(&s.unsub_method).label(),
    );
    for subj in subjects {
        out.push_str(&format!("- {}\n", truncate_chars(subj, 140)));
    }
    if let Some(snip) = &s.sample_snippet {
        out.push_str(&format!("Latest email preview: {}\n", truncate_chars(snip, 300)));
    }
    out
}

pub fn sender_questions() -> Value {
    let criteria: serde_json::Map<String, Value> =
        CATEGORIES.iter().map(|(k, d)| (k.to_string(), json!(d))).collect();
    json!({
        "category": {
            "type": "choice",
            "instructions": "What kind of email sender is this, based on its subjects, preview and stats?",
            "criteria": criteria
        },
        "relevant": {
            "type": "noul",
            "instructions": "Does the user still get real value from this sender? Consider how often they open it, whether they reply or star it, and whether the content is useful rather than pure promotion.",
            "criteria": {
                "true": "The user engages with it or it carries information they need",
                "false": "The user ignores it and it is promotional or noise"
            }
        },
        "salesiness": {
            "type": "score",
            "instructions": "How sales-driven is this sender's content?",
            "criteria": ["none", "occasional promotion", "mostly promotion", "pure sales blasts"]
        }
    })
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Verdict {
    pub category: Option<String>,
    pub category_prob: Option<f64>,
    pub margin: Option<f64>,
    pub relevant: Option<f64>,
    pub salesiness: Option<f64>,
    pub unanswered: Vec<String>,
}

pub fn verdict_from_jev(d: &Decision) -> Verdict {
    let mut v = Verdict::default();
    for key in ["category", "relevant", "salesiness"] {
        match d.answers.get(key) {
            None | Some(Answer::Refusal) => v.unanswered.push(key.to_string()),
            Some(a) => match (key, a) {
                ("category", Answer::Choice { choice, .. }) => {
                    v.category = Some(choice.clone());
                    v.category_prob = a.choice_prob();
                    v.margin = a.margin();
                }
                ("relevant", Answer::Noul { value, .. }) => v.relevant = Some(*value),
                ("salesiness", Answer::Score { value, .. }) => v.salesiness = Some(*value),
                _ => v.unanswered.push(key.to_string()),
            },
        }
    }
    v
}

/// Why Jev's answer isn't good enough on its own, if it isn't (thresholds from `AiConfig`).
pub fn escalation_reason(v: &Verdict, cfg: &AiConfig) -> Option<String> {
    if !v.unanswered.is_empty() {
        return Some(format!("Jev did not answer: {}", v.unanswered.join(", ")));
    }
    if v.category_prob.unwrap_or(0.0) < cfg.escalate_min_prob {
        return Some(format!("low category confidence ({:.0}%)", v.category_prob.unwrap_or(0.0) * 100.0));
    }
    if v.margin.unwrap_or(1.0) < cfg.escalate_min_margin {
        return Some("top two categories too close".into());
    }
    let r = v.relevant.unwrap_or(0.5);
    if r > cfg.relevant_band_lo && r < cfg.relevant_band_hi {
        return Some(format!("relevance undecided ({r:.2})"));
    }
    None
}

pub const ANALYST_SYSTEM: &str = "You triage email senders for a mailbox clean-up tool. \
Decide what kind of sender it is and whether the user still benefits from it. \
Receipts, OTP codes, banking, bills, shipping and account-security mail are 'transactional'. \
Reply with JSON only: {\"category\": one of [marketing, newsletter, transactional, social, personal, spam_suspect], \
\"relevant\": number 0..1, \"salesiness\": number 0..3, \"reason\": \"one plain sentence, max 25 words, explaining why this sender should be kept or cleaned up\"}";

pub fn analyst_prompt(state: &str, v: &Verdict, why: &str) -> String {
    format!(
        "{state}\nA fast classifier was unsure ({why}). Its tentative answers: category={:?} (p={:?}), relevant={:?}, salesiness={:?}.\nGive your own judgement.",
        v.category, v.category_prob, v.relevant, v.salesiness
    )
}

/// Merge analyst JSON over Jev's verdict. Values the analyst omits keep Jev's answer.
pub fn merge_analyst(mut v: Verdict, a: &Value) -> (Verdict, Option<String>) {
    if let Some(c) = a.get("category").and_then(Value::as_str) {
        if CATEGORIES.iter().any(|(k, _)| *k == c) {
            if v.category.as_deref() != Some(c) {
                v.category_prob = None;
            }
            v.category = Some(c.to_string());
            v.unanswered.retain(|k| k != "category");
        }
    }
    if let Some(r) = a.get("relevant").and_then(Value::as_f64) {
        v.relevant = Some(r.clamp(0.0, 1.0));
        v.unanswered.retain(|k| k != "relevant");
    }
    if let Some(s) = a.get("salesiness").and_then(Value::as_f64) {
        v.salesiness = Some(s.clamp(0.0, 3.0));
        v.unanswered.retain(|k| k != "salesiness");
    }
    let reason = a.get("reason").and_then(Value::as_str).map(|s| truncate_chars(s.trim(), 220));
    (v, reason)
}

fn category_label(c: &str) -> &str {
    match c {
        "marketing" => "Marketing",
        "newsletter" => "Newsletter",
        "transactional" => "Transactional",
        "social" => "Social",
        "personal" => "Personal",
        "spam_suspect" => "Spam suspect",
        other => other,
    }
}

/// Deterministic "why is this still in my inbox?" sentence (Jev doesn't write prose).
pub fn why_still_here(s: &SenderStats, v: &Verdict, analyst_reason: Option<&str>) -> String {
    let cat = match (&v.category, v.category_prob) {
        (Some(c), Some(p)) => format!("{} ({:.0}%)", category_label(c), p * 100.0),
        (Some(c), None) => category_label(c).to_string(),
        (None, _) => "Unclassified".into(),
    };
    let opened = s.msg_count - s.unread_count;
    let last = s.last_opened.map(|t| format!("last opened {}", fmt_date(t))).unwrap_or_else(|| "never opened".into());
    let mut out = format!(
        "{cat} · {} emails, opened {opened} ({:.0}%) · {last} · {}",
        s.msg_count,
        s.read_rate * 100.0,
        UnsubMethod::parse(&s.unsub_method).label()
    );
    if let Some(sales) = v.salesiness {
        out.push_str(&format!(" · salesiness {sales:.1}/3"));
    }
    if let Some(r) = analyst_reason {
        out.push_str(&format!(". {r}"));
    }
    out
}

/// AI-side never-touch lock (transactional / personal), on top of the scan's locks.
pub fn ai_lock(v: &Verdict) -> Option<String> {
    match v.category.as_deref() {
        Some("transactional") => Some("classified as transactional (receipts/OTP/bank)".into()),
        Some("personal") => Some("classified as personal mail".into()),
        _ => None,
    }
}

/// Assisted-mode recommendation: `keep` | `unsubscribe` | `block` | `review`.
pub fn recommend(s: &SenderStats, v: &Verdict, locked: bool) -> &'static str {
    if locked {
        return "keep";
    }
    let method = UnsubMethod::parse(&s.unsub_method);
    let cat = v.category.as_deref().unwrap_or("");
    if cat == "spam_suspect" || (s.safety == "suspect" && matches!(cat, "marketing" | "newsletter")) {
        return "block";
    }
    let irrelevant = v.relevant.map(|r| r <= 0.30).unwrap_or(false);
    if matches!(cat, "marketing" | "newsletter" | "social") && irrelevant {
        return if method == UnsubMethod::None { "block" } else { "unsubscribe" };
    }
    if v.relevant.map(|r| r >= 0.70).unwrap_or(false) {
        return "keep";
    }
    "review"
}

/// §4c level-2 criteria 1–5 (criteria 6 "seen in a reviewed scan" and 7 "daily cap" are runtime).
pub fn auto_eligible(s: &SenderStats, v: &Verdict, locked: bool, now: i64, cfg: &AiConfig) -> bool {
    let unopened_recently =
        s.last_opened.map(|t| now - t > cfg.auto_unopened_days as i64 * 86_400).unwrap_or(true);
    !locked
        && UnsubMethod::parse(&s.unsub_method).is_automatic()
        && s.safety == "safe"
        && v.unanswered.is_empty()
        && v.category.as_deref() == Some("marketing")
        && v.category_prob.unwrap_or(0.0) >= cfg.auto_min_prob
        && v.relevant.map(|r| r <= cfg.auto_max_relevant).unwrap_or(false)
        && v.salesiness.map(|x| x >= cfg.auto_min_salesiness).unwrap_or(false)
        && s.msg_count >= cfg.auto_min_messages
        && unopened_recently
        && s.replied_count == 0
        && s.flagged_count == 0
        && !s.you_wrote_to
}

pub struct Classifier<'a> {
    pub jev: &'a JevClient,
    pub analyst: Option<&'a AnalystClient>,
    pub cfg: &'a AiConfig,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub row: VerdictRow,
    pub escalated: Option<String>,
    /// Set when escalation was attempted but the analyst call failed (Jev's answer is kept).
    pub analyst_error: Option<String>,
}

impl Classifier<'_> {
    pub fn classify(&self, sender: &Sender, subjects: &[String]) -> Result<Outcome> {
        let s = &sender.stats;
        let state = build_state(s, subjects);
        let d = self.jev.decide(&state, &sender_questions(), Some("macsweep-classify"))?;
        let mut cost = d.cost;
        let mut v = verdict_from_jev(&d);
        let mut decided_by = "jev".to_string();
        let mut model_used = self.jev.model.clone();
        let mut analyst_reason = None;
        let mut analyst_error = None;

        let escalated = escalation_reason(&v, self.cfg);
        if let (Some(why), Some(analyst)) = (&escalated, self.analyst) {
            match analyst.complete_json(ANALYST_SYSTEM, &analyst_prompt(&state, &v, why), 1200) {
                Ok(c) => {
                    cost += c.cost;
                    let (merged, reason) = merge_analyst(v, &c.json);
                    v = merged;
                    analyst_reason = reason;
                    decided_by = "jev+analyst".into();
                    model_used = format!("{} + {}", self.jev.model, analyst.model);
                }
                Err(e) => analyst_error = Some(format!("{e:#}")),
            }
        }

        let ai_lock_reason = ai_lock(&v);
        let locked = s.never_touch || ai_lock_reason.is_some();
        let now = Utc::now().timestamp();
        Ok(Outcome {
            row: VerdictRow {
                why_still_here: why_still_here(s, &v, analyst_reason.as_deref()),
                recommendation: recommend(s, &v, locked).to_string(),
                auto_eligible: auto_eligible(s, &v, locked, now, self.cfg),
                category: v.category,
                category_prob: v.category_prob,
                relevant: v.relevant,
                salesiness: v.salesiness,
                decided_by,
                analyst_reason,
                jev_raw_json: Some(d.raw.to_string()),
                model_used,
                ai_cost: cost,
                lock_reason: ai_lock_reason,
            },
            escalated,
            analyst_error,
        })
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BatchSummary {
    pub classified: usize,
    pub escalated: usize,
    pub failed: usize,
    pub cost: f64,
    pub stopped_by_budget: bool,
    pub analyst_disabled: bool,
}

/// Progress for one sender: `(index, total, address, Ok(row) | Err(message))`.
pub type ClassifyProgress<'a> = &'a mut dyn FnMut(usize, usize, &str, &std::result::Result<VerdictRow, String>);

/// Classify up to `limit` senders (unclassified only unless `all`), with budget guard and
/// analyst circuit breaker. Shared by the GUI; the CLI has its own printing loop.
#[allow(clippy::too_many_arguments)]
pub fn run_batch(
    store: &Store,
    account_id: i64,
    cfg: &AiConfig,
    jev: &JevClient,
    analyst: Option<&AnalystClient>,
    limit: usize,
    all: bool,
    progress: ClassifyProgress,
) -> Result<BatchSummary> {
    let mut classifier = Classifier { jev, analyst, cfg };
    let list = store.senders(account_id, "count", limit, !all)?;
    let mut sum = BatchSummary::default();
    let mut analyst_fail_streak = 0;
    for (i, s) in list.iter().enumerate() {
        if sum.cost >= cfg.max_cost_per_run {
            sum.stopped_by_budget = true;
            break;
        }
        let subjects = store.recent_subjects(account_id, &s.stats.address, 5)?;
        match classifier.classify(s, &subjects) {
            Ok(out) => {
                store.save_verdict(s.id, &out.row)?;
                sum.cost += out.row.ai_cost;
                sum.classified += 1;
                if out.escalated.is_some() {
                    sum.escalated += 1;
                    if out.analyst_error.is_some() {
                        analyst_fail_streak += 1;
                    } else {
                        analyst_fail_streak = 0;
                    }
                    if analyst_fail_streak >= 3 && classifier.analyst.is_some() {
                        classifier.analyst = None;
                        sum.analyst_disabled = true;
                    }
                }
                progress(i, list.len(), &s.stats.address, &Ok(out.row));
            }
            Err(e) => {
                sum.failed += 1;
                progress(i, list.len(), &s.stats.address, &Err(format!("{e:#}")));
                if sum.failed >= 3 && sum.failed == i + 1 {
                    anyhow::bail!("the first {} calls failed: {e:#}", sum.failed);
                }
            }
        }
    }
    Ok(sum)
}

/// Recompute sender stats/safety from stored messages and re-derive recommendation,
/// auto-eligibility and the "why" sentence from stored AI answers. Free: no Gmail or AI calls.
/// Runs after every scan (so new rules and fresh stats apply) and via `macsweep rescore`.
pub fn rescore(store: &mut Store, account_id: i64, cfg: &AiConfig) -> Result<usize> {
    let messages = store.messages(account_id)?;
    let samples = store.samples(account_id)?;
    let sent = store.sent_recipients(account_id)?;
    store.replace_sender_stats(account_id, &aggregate(&messages, &samples, &sent))?;

    let now = Utc::now().timestamp();
    let mut n = 0;
    for s in store.senders(account_id, "count", usize::MAX >> 1, false)? {
        let Some(row) = &s.verdict else { continue };
        let v = Verdict {
            category: row.category.clone(),
            category_prob: row.category_prob,
            margin: None,
            relevant: row.relevant,
            salesiness: row.salesiness,
            unanswered: [("category", row.category.is_none()), ("relevant", row.relevant.is_none()), ("salesiness", row.salesiness.is_none())]
                .iter()
                .filter(|(_, missing)| *missing)
                .map(|(k, _)| k.to_string())
                .collect(),
        };
        let lock = ai_lock(&v);
        let locked = s.stats.never_touch || lock.is_some();
        let reason = row.analyst_reason.as_deref().filter(|r| !r.starts_with("(analyst unavailable"));
        store.update_derived(
            s.id,
            &why_still_here(&s.stats, &v, reason),
            recommend(&s.stats, &v, locked),
            auto_eligible(&s.stats, &v, locked, now, cfg),
            lock.as_deref(),
        )?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> AiConfig {
        AiConfig::default()
    }

    fn promo_sender() -> SenderStats {
        SenderStats {
            address: "info@mail.shop.com".into(),
            domain: "mail.shop.com".into(),
            display_name: Some("Shop".into()),
            msg_count: 214,
            unread_count: 212,
            read_rate: 2.0 / 214.0,
            last_opened: Some(1_700_000_000),
            gmail_category: Some("promotions".into()),
            unsub_method: "oneclick".into(),
            safety: "safe".into(),
            ..Default::default()
        }
    }

    fn sure_marketing() -> Verdict {
        Verdict {
            category: Some("marketing".into()),
            category_prob: Some(0.96),
            margin: Some(0.9),
            relevant: Some(0.04),
            salesiness: Some(2.8),
            unanswered: vec![],
        }
    }

    #[test]
    fn confident_jev_is_not_escalated_and_is_auto_eligible() {
        let s = promo_sender();
        let v = sure_marketing();
        assert_eq!(escalation_reason(&v, &cfg()), None);
        assert_eq!(recommend(&s, &v, false), "unsubscribe");
        assert!(auto_eligible(&s, &v, false, 1_800_000_000, &cfg()));
        let why = why_still_here(&s, &v, None);
        assert!(why.starts_with("Marketing (96%) · 214 emails, opened 2 (1%)"), "{why}");
        assert!(why.contains("one-click unsubscribe"));
    }

    #[test]
    fn escalation_triggers() {
        let mut v = sure_marketing();
        v.unanswered = vec!["relevant".into()];
        assert!(escalation_reason(&v, &cfg()).unwrap().contains("did not answer"));
        let mut v = sure_marketing();
        v.category_prob = Some(0.5);
        assert!(escalation_reason(&v, &cfg()).unwrap().contains("low category"));
        let mut v = sure_marketing();
        v.margin = Some(0.1);
        assert!(escalation_reason(&v, &cfg()).is_some());
        let mut v = sure_marketing();
        v.relevant = Some(0.5);
        assert!(escalation_reason(&v, &cfg()).unwrap().contains("relevance"));
    }

    #[test]
    fn locks_and_safety_override_models() {
        let s = promo_sender();
        let mut v = sure_marketing();
        assert_eq!(recommend(&s, &v, true), "keep");
        assert!(!auto_eligible(&s, &v, true, 1_800_000_000, &cfg()));
        v.category = Some("transactional".into());
        assert!(ai_lock(&v).is_some());

        let mut suspect = promo_sender();
        suspect.safety = "suspect".into();
        assert_eq!(recommend(&suspect, &sure_marketing(), false), "block");
        assert!(!auto_eligible(&suspect, &sure_marketing(), false, 1_800_000_000, &cfg()));

        let mut link_only = promo_sender();
        link_only.unsub_method = "body_link".into();
        assert!(!auto_eligible(&link_only, &sure_marketing(), false, 1_800_000_000, &cfg()));
        let mut nothing = promo_sender();
        nothing.unsub_method = "none".into();
        assert_eq!(recommend(&nothing, &sure_marketing(), false), "block");
    }

    #[test]
    fn analyst_merge() {
        let mut v = sure_marketing();
        v.unanswered = vec!["relevant".into()];
        v.relevant = None;
        let (m, reason) = merge_analyst(
            v,
            &json!({"category":"newsletter","relevant":0.8,"reason":"You open most issues."}),
        );
        assert_eq!(m.category.as_deref(), Some("newsletter"));
        assert_eq!(m.category_prob, None);
        assert_eq!(m.relevant, Some(0.8));
        assert!(m.unanswered.is_empty());
        assert_eq!(reason.as_deref(), Some("You open most issues."));
        // unknown category ignored
        let (m2, _) = merge_analyst(sure_marketing(), &json!({"category":"bogus"}));
        assert_eq!(m2.category.as_deref(), Some("marketing"));
    }

    #[test]
    fn state_contains_no_more_than_needed() {
        let mut s = promo_sender();
        s.sample_snippet = Some("x".repeat(1000));
        let st = build_state(&s, &["11.11 Sale".into()]);
        assert!(st.contains("- 11.11 Sale"));
        assert!(st.contains("one-click unsubscribe"));
        assert!(st.len() < 1200, "{}", st.len());
    }
}
