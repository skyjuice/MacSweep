//! P1 clean engine: plan → unsubscribe → archive → log (with undo).
//!
//! Rules (deterministic, never decided by a model):
//! - Only senders whose effective decision is `unsubscribe` or `block` are touched. Locked
//!   (never-touch) senders are skipped unless the user explicitly decided otherwise.
//! - Suspect senders are never clicked or mailed; their mail is archived (block).
//! - Archive only: mail leaves the INBOX but stays in All Mail. Starred mail is never moved.
//! - Every archive is logged with the Message-IDs so `undo` can put it back.

use crate::mail::{InboxMsg, MailActions};
use crate::store::{Sender, Store};
use crate::unsub::{parse_mailto, UnsubMethod};
use anyhow::{anyhow, Result};
use serde_json::json;
use std::collections::HashSet;
use std::time::Duration;

/// After this long, new mail from an unsubscribed sender means they ignored the request.
pub const IGNORE_GRACE_SECS: i64 = 3 * 86_400;

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// RFC 8058 POST, no browser.
    OneClick(String),
    /// Send the unsubscribe email from the user's account.
    Mailto(String),
    /// Needs a web page; opened for the user to finish (agent comes in P2).
    Page(String),
    /// No safe unsubscribe: archive now, archive future mail on every clean.
    Block,
    /// Already handled earlier; just archive mail that arrived since.
    Sweep,
}

impl Step {
    pub fn label(&self) -> &'static str {
        match self {
            Step::OneClick(_) => "one-click unsubscribe",
            Step::Mailto(_) => "unsubscribe by email",
            Step::Page(_) => "unsubscribe page (you finish it)",
            Step::Block => "block (archive only)",
            Step::Sweep => "sweep new mail",
        }
    }
    pub fn target(&self) -> Option<&str> {
        match self {
            Step::OneClick(t) | Step::Mailto(t) | Step::Page(t) => Some(t),
            _ => None,
        }
    }
    fn method(&self) -> &'static str {
        match self {
            Step::OneClick(_) => "oneclick",
            Step::Mailto(_) => "mailto",
            Step::Page(_) => "page",
            Step::Block => "block",
            Step::Sweep => "sweep",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlanItem {
    pub sender: Sender,
    pub step: Step,
    pub auto_eligible: bool,
    /// Messages from this sender in the local index (server may hold more, older ones).
    pub indexed_messages: i64,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Selection {
    /// Only senders meeting every level-2 auto criterion.
    pub auto_only: bool,
    /// Only senders matching any of these (address / domain / name, case-insensitive).
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub limit: Option<usize>,
}

fn matches(s: &Sender, pattern: &str) -> bool {
    let p = pattern.trim().to_lowercase();
    s.stats.address.contains(&p)
        || s.stats.domain.contains(&p)
        || s.stats.display_name.as_deref().map(|n| n.to_lowercase().contains(&p)).unwrap_or(false)
}

/// Decide what to do for one sender, or `None` to leave it alone.
pub fn step_for(s: &Sender, now: i64, inbox_since_acted: i64, newest_since_acted: Option<i64>) -> Option<(Step, Option<String>)> {
    // Previously handled senders: only sweep mail that came back.
    if s.status != "active" {
        if s.user_decision.as_deref() == Some("keep") || inbox_since_acted == 0 {
            return None;
        }
        let ignored = s.status == "unsubscribed"
            && s.acted_at.zip(newest_since_acted).map(|(a, n)| n > a + IGNORE_GRACE_SECS && now > a + IGNORE_GRACE_SECS).unwrap_or(false);
        let note = ignored.then(|| "kept mailing after unsubscribe → now blocked".to_string());
        return Some((if ignored { Step::Block } else { Step::Sweep }, note));
    }
    let decision = s.decision();
    let user_override = s.user_decision.is_some();
    if s.stats.never_touch && !user_override {
        return None;
    }
    match decision {
        "block" => Some((Step::Block, None)),
        "unsubscribe" => {
            if s.stats.safety != "safe" {
                return Some((Step::Block, Some(format!("not clicked: {}", s.stats.safety_reason))));
            }
            let target = s.stats.unsub_target.clone();
            let step = match (UnsubMethod::parse(&s.stats.unsub_method), target) {
                (UnsubMethod::OneClick, Some(t)) => Step::OneClick(t),
                (UnsubMethod::Mailto, Some(t)) => Step::Mailto(t),
                (UnsubMethod::Http | UnsubMethod::BodyLink, Some(t)) => Step::Page(t),
                _ => Step::Block,
            };
            Some((step, None))
        }
        _ => None,
    }
}

/// Build the plan. Pure read of the local DB, no network.
pub fn plan(store: &Store, account_id: i64, sel: &Selection) -> Result<Vec<PlanItem>> {
    let now = crate::store::now();
    let mut items = vec![];
    for s in store.senders(account_id, "count", usize::MAX >> 1, false)? {
        if !sel.include.is_empty() && !sel.include.iter().any(|p| matches(&s, p)) {
            continue;
        }
        if sel.exclude.iter().any(|p| matches(&s, p)) {
            continue;
        }
        let auto = s.verdict.as_ref().map(|v| v.auto_eligible).unwrap_or(false) && s.user_decision.is_none();
        if sel.auto_only && !(auto && s.status == "active") {
            continue;
        }
        let (since_count, newest) = if s.status != "active" {
            store.inbox_count_from(account_id, &s.stats.address, s.acted_at)?
        } else {
            (0, None)
        };
        let Some((step, note)) = step_for(&s, now, since_count, newest) else { continue };
        let (indexed, _) = store.inbox_count_from(account_id, &s.stats.address, None)?;
        items.push(PlanItem { sender: s, step, auto_eligible: auto, indexed_messages: indexed, note });
    }
    // Auto-eligible first (highest confidence), then biggest senders.
    items.sort_by(|a, b| b.auto_eligible.cmp(&a.auto_eligible).then(b.indexed_messages.cmp(&a.indexed_messages)));
    if let Some(l) = sel.limit {
        items.truncate(l);
    }
    Ok(items)
}

// ---------------------------------------------------------------------------------------
// transports

pub trait UnsubTransport {
    /// RFC 8058 one-click POST. Returns the HTTP status.
    fn one_click(&self, url: &str) -> Result<u16>;
    /// Send an unsubscribe email from the user's account.
    fn send_mail(&self, to: &str, subject: &str, body: &str) -> Result<()>;
}

/// Real transport: reqwest for one-click, Gmail SMTP (same App Password) for mailto.
pub struct LiveTransport {
    http: reqwest::blocking::Client,
    from: String,
    app_password: String,
}

impl LiveTransport {
    pub fn new(from: &str, app_password: &str) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(20))
            // RFC 8058: a plain POST, no cookies/auth; don't follow redirects to tracking pages.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Mozilla/5.0 (Macintosh) MacSweep/0.1 (List-Unsubscribe=One-Click)")
            .build()?;
        Ok(Self { http, from: from.to_string(), app_password: app_password.to_string() })
    }
}

impl UnsubTransport for LiveTransport {
    fn one_click(&self, url: &str) -> Result<u16> {
        let resp = self
            .http
            .post(url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body("List-Unsubscribe=One-Click")
            .send()?;
        Ok(resp.status().as_u16())
    }

    fn send_mail(&self, to: &str, subject: &str, body: &str) -> Result<()> {
        use lettre::transport::smtp::authentication::Credentials;
        use lettre::{Message, SmtpTransport, Transport};
        let msg = Message::builder()
            .from(self.from.parse().map_err(|e| anyhow!("from address: {e}"))?)
            .to(to.parse().map_err(|e| anyhow!("unsubscribe address {to}: {e}"))?)
            .subject(subject)
            .body(body.to_string())?;
        let smtp = SmtpTransport::relay("smtp.gmail.com")?
            .credentials(Credentials::new(self.from.clone(), self.app_password.clone()))
            .timeout(Some(Duration::from_secs(30)))
            .build();
        smtp.send(&msg).map_err(|e| anyhow!("Gmail SMTP: {e}"))?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// execution

#[derive(Debug, Clone, PartialEq)]
pub struct ItemResult {
    /// `unsubscribed` | `requested` | `needs_user` | `failed` | `blocked` | `swept`
    pub outcome: String,
    pub detail: Option<String>,
    pub archived: usize,
    pub archived_bytes: u64,
    pub skipped_starred: usize,
    pub page_url: Option<String>,
}

fn unsubscribe(step: &Step, t: &dyn UnsubTransport) -> (String, Option<u16>, Option<String>) {
    match step {
        Step::OneClick(url) => match t.one_click(url) {
            Ok(code) if (200..400).contains(&code) => ("unsubscribed".into(), Some(code), None),
            Ok(code) => ("failed".into(), Some(code), Some(format!("server answered HTTP {code}"))),
            Err(e) => ("failed".into(), None, Some(format!("{e:#}"))),
        },
        Step::Mailto(target) => match parse_mailto(target) {
            None => ("failed".into(), None, Some("invalid mailto target".into())),
            Some(m) => match t.send_mail(&m.to, &m.subject, &m.body) {
                Ok(()) => ("requested".into(), None, Some(format!("emailed {}", m.to))),
                Err(e) => ("failed".into(), None, Some(format!("{e:#}"))),
            },
        },
        Step::Page(url) => ("needs_user".into(), None, Some(format!("open {url}"))),
        Step::Block => ("blocked".into(), None, None),
        Step::Sweep => ("swept".into(), None, None),
    }
}

/// Run one plan item: unsubscribe (if any), then archive all INBOX mail from the sender.
pub fn execute(
    item: &PlanItem,
    run_id: i64,
    account_id: i64,
    store: &Store,
    mail: &mut dyn MailActions,
    transport: &dyn UnsubTransport,
) -> Result<ItemResult> {
    let s = &item.sender;
    let addr = s.stats.address.as_str();

    // 1) Unsubscribe
    let (outcome, http_status, detail) = unsubscribe(&item.step, transport);
    if !matches!(item.step, Step::Sweep) {
        store.record_attempt(
            run_id, account_id, s.id, addr, item.step.method(), item.step.target(), http_status, &outcome,
            detail.as_deref().or(item.note.as_deref()),
        )?;
    }

    // 2) Archive (never starred mail)
    let msgs: Vec<InboxMsg> = mail.inbox_messages_from(addr)?;
    let (starred, movable): (Vec<_>, Vec<_>) = msgs.into_iter().partition(|m| m.flagged);
    let uids: Vec<u32> = movable.iter().map(|m| m.uid).collect();
    let bytes: u64 = movable.iter().map(|m| m.size as u64).sum();
    if !uids.is_empty() {
        mail.archive(&uids)?;
        let ids: Vec<&str> = movable.iter().filter_map(|m| m.message_id.as_deref()).collect();
        let payload = json!({
            "address": addr,
            "message_ids": ids,
            "without_message_id": movable.len() - ids.len(),
            "step": item.step.label(),
        });
        store.record_action(run_id, account_id, "archive", s.id, addr, uids.len(), bytes, &payload.to_string())?;
        let keep: Vec<u32> = starred.iter().map(|m| m.uid).collect();
        store.delete_messages_from(account_id, addr, &keep)?;
    }

    // 3) Status
    let status = match outcome.as_str() {
        "unsubscribed" | "requested" => "unsubscribed",
        "needs_user" => "needs_user",
        "failed" => "unsub_failed",
        "blocked" if item.note.as_deref().map(|n| n.contains("kept mailing")).unwrap_or(false) => "ignored_unsub",
        "blocked" => "blocked",
        _ => s.status.as_str(),
    };
    let acted = (!matches!(item.step, Step::Sweep)).then(crate::store::now);
    store.set_sender_status(s.id, status, acted)?;

    Ok(ItemResult {
        outcome,
        detail,
        archived: uids.len(),
        archived_bytes: bytes,
        skipped_starred: starred.len(),
        page_url: match &item.step {
            Step::Page(u) => Some(u.clone()),
            _ => None,
        },
    })
}

// ---------------------------------------------------------------------------------------
// undo

#[derive(Debug, Clone, Default)]
pub struct UndoReport {
    pub actions: usize,
    pub restored: usize,
    pub expected: usize,
}

/// Restore archived mail for the given actions and mark those senders `keep`, so the next
/// clean doesn't archive them again. Unsubscribes themselves can't be undone.
pub fn undo(store: &Store, actions: &[crate::store::ActionRow], mail: &mut dyn MailActions) -> Result<UndoReport> {
    let mut rep = UndoReport::default();
    for a in actions.iter().filter(|a| a.kind == "archive" && a.undone_at.is_none()) {
        let v: serde_json::Value = serde_json::from_str(&a.payload).unwrap_or_default();
        let address = v["address"].as_str().or(a.address.as_deref()).unwrap_or_default().to_string();
        let ids: HashSet<String> = v["message_ids"]
            .as_array()
            .map(|xs| xs.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        if address.is_empty() || ids.is_empty() {
            continue;
        }
        rep.expected += ids.len();
        rep.restored += mail.restore_to_inbox(&address, &ids)?;
        store.mark_action_undone(a.id)?;
        if let Some(sid) = a.sender_id {
            store.set_user_decision(sid, Some("keep"))?;
        }
        rep.actions += 1;
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{SenderStats, VerdictRow};

    fn sender(method: &str, rec: &str) -> Sender {
        Sender {
            id: 1,
            status: "active".into(),
            stats: SenderStats {
                address: "deals@shop.com".into(),
                domain: "shop.com".into(),
                unsub_method: method.into(),
                unsub_target: Some(match method {
                    "mailto" => "mailto:u@shop.com".into(),
                    _ => "https://shop.com/u".into(),
                }),
                safety: "safe".into(),
                ..Default::default()
            },
            verdict: Some(VerdictRow { recommendation: rec.into(), ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn steps_follow_method_decision_and_safety() {
        let now = 1_800_000_000;
        assert_eq!(step_for(&sender("oneclick", "unsubscribe"), now, 0, None).unwrap().0, Step::OneClick("https://shop.com/u".into()));
        assert_eq!(step_for(&sender("mailto", "unsubscribe"), now, 0, None).unwrap().0, Step::Mailto("mailto:u@shop.com".into()));
        assert_eq!(step_for(&sender("body_link", "unsubscribe"), now, 0, None).unwrap().0, Step::Page("https://shop.com/u".into()));
        assert_eq!(step_for(&sender("none", "unsubscribe"), now, 0, None).unwrap().0, Step::Block);
        assert_eq!(step_for(&sender("oneclick", "block"), now, 0, None).unwrap().0, Step::Block);
        assert!(step_for(&sender("oneclick", "keep"), now, 0, None).is_none());
        assert!(step_for(&sender("oneclick", "review"), now, 0, None).is_none());

        let mut suspect = sender("oneclick", "unsubscribe");
        suspect.stats.safety = "suspect".into();
        assert_eq!(step_for(&suspect, now, 0, None).unwrap().0, Step::Block);
    }

    #[test]
    fn locks_and_user_overrides() {
        let now = 1_800_000_000;
        let mut locked = sender("oneclick", "unsubscribe");
        locked.stats.never_touch = true;
        assert!(step_for(&locked, now, 0, None).is_none());
        locked.user_decision = Some("unsubscribe".into());
        assert!(step_for(&locked, now, 0, None).is_some(), "explicit user choice wins");
        let mut kept = sender("oneclick", "unsubscribe");
        kept.user_decision = Some("keep".into());
        assert!(step_for(&kept, now, 0, None).is_none());
    }

    #[test]
    fn follow_up_sweeps_and_ignored_unsubscribes() {
        let mut s = sender("oneclick", "unsubscribe");
        s.status = "unsubscribed".into();
        s.acted_at = Some(1_000_000);
        assert!(step_for(&s, 2_000_000, 0, None).is_none(), "nothing new → nothing to do");
        assert_eq!(step_for(&s, 1_100_000, 2, Some(1_050_000)).unwrap().0, Step::Sweep, "within grace");
        let (step, note) = step_for(&s, 2_000_000, 2, Some(1_900_000)).unwrap();
        assert_eq!(step, Step::Block);
        assert!(note.unwrap().contains("kept mailing"));
    }
}

// ---------------------------------------------------------------------------------------
// batch runner (shared by the GUI; the CLI prints per item itself)

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RunSummary {
    pub run_id: i64,
    pub processed: usize,
    pub archived: usize,
    pub archived_bytes: u64,
    pub skipped_starred: usize,
    pub errors: usize,
    pub outcomes: std::collections::BTreeMap<String, usize>,
    /// `(address, url)` of unsubscribe pages the user must finish.
    pub pages: Vec<(String, String)>,
    pub aborted: Option<String>,
}

/// Per-item callback: `(index, item, Ok(result) | Err(message))`.
pub type ItemCallback<'a> = &'a mut dyn FnMut(usize, &PlanItem, &std::result::Result<ItemResult, String>);

/// Execute a plan item by item, reporting each result. Stops if the first 3 items all error.
pub fn run_plan(
    items: &[PlanItem],
    account_id: i64,
    store: &Store,
    mail: &mut dyn MailActions,
    transport: &dyn UnsubTransport,
    on_item: ItemCallback,
) -> Result<RunSummary> {
    let run_id = store.start_run(account_id, "clean", false)?;
    let mut sum = RunSummary { run_id, ..Default::default() };
    for (i, it) in items.iter().enumerate() {
        let r = execute(it, run_id, account_id, store, mail, transport).map_err(|e| format!("{e:#}"));
        on_item(i, it, &r);
        sum.processed += 1;
        match r {
            Ok(r) => {
                sum.archived += r.archived;
                sum.archived_bytes += r.archived_bytes;
                sum.skipped_starred += r.skipped_starred;
                *sum.outcomes.entry(r.outcome.clone()).or_default() += 1;
                if let Some(u) = r.page_url {
                    sum.pages.push((it.sender.stats.address.clone(), u));
                }
            }
            Err(_) => {
                sum.errors += 1;
                if sum.errors >= 3 && sum.errors == i + 1 {
                    sum.aborted = Some("the first 3 senders all failed".into());
                    break;
                }
            }
        }
    }
    let text = format!(
        "{} · archived {} emails · {} errors{}",
        sum.outcomes.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", "),
        sum.archived,
        sum.errors,
        sum.aborted.as_deref().map(|a| format!(" · aborted: {a}")).unwrap_or_default()
    );
    store.finish_run(run_id, &text)?;
    Ok(sum)
}
