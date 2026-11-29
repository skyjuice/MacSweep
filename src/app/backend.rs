//! UI ↔ engine bridge. The web UI sends `{id, cmd, ...}`; quick commands reply immediately,
//! long jobs (scan / classify / clean / undo / AI test) run on a worker thread and stream
//! `progress` events. Only one long job runs at a time.

use crate::ai::analyst::AnalystClient;
use crate::ai::config::{self as aiconfig, AiConfig};
use crate::ai::jev::JevClient;
use crate::classify::{fmt_date, run_batch};
use crate::clean::{plan, run_plan, LiveTransport, PlanItem, Selection, Step};
use crate::config::{self, keys};
use crate::mail::gmail_imap::GmailImap;
use crate::onboarding;
use crate::scan::{run_scan, Progress, ScanOptions};
use crate::secrets;
use crate::store::{Sender, Store};
use crate::unsub::UnsubMethod;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub type Emit = Arc<dyn Fn(Value) + Send + Sync>;

pub struct Backend {
    db_path: PathBuf,
    emit: Emit,
    busy: Arc<AtomicBool>,
}

fn open(db: &std::path::Path) -> Result<Store> {
    Store::open(db)
}

fn account(store: &Store) -> Result<(String, i64)> {
    let email = store.get_setting(keys::ACCOUNT_EMAIL)?.context("Not set up yet: connect Gmail first.")?;
    let id = store.ensure_account("gmail", &email)?;
    Ok((email, id))
}

fn s_opt(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

fn selection_from(v: &Value) -> Selection {
    let list = |k: &str| -> Vec<String> {
        v.get(k)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    };
    Selection {
        auto_only: v.get("autoOnly").and_then(Value::as_bool).unwrap_or(false),
        include: list("include"),
        exclude: list("exclude"),
        limit: v.get("limit").and_then(Value::as_u64).map(|n| n as usize),
    }
}

pub fn sender_json(s: &Sender) -> Value {
    let st = &s.stats;
    let v = s.verdict.as_ref();
    json!({
        "id": s.id,
        "address": st.address,
        "name": st.display_name,
        "domain": st.domain,
        "count": st.msg_count,
        "unread": st.unread_count,
        "readRate": st.read_rate,
        "bytes": st.total_bytes,
        "lastSeen": fmt_date(st.last_seen),
        "lastOpened": st.last_opened.map(fmt_date),
        "tab": st.gmail_category,
        "method": st.unsub_method,
        "methodLabel": UnsubMethod::parse(&st.unsub_method).label(),
        "target": st.unsub_target,
        "safety": st.safety,
        "safetyReason": st.safety_reason,
        "locked": st.never_touch,
        "lockReason": st.never_touch_reason,
        "snippet": st.sample_snippet,
        "category": v.and_then(|v| v.category.clone()),
        "prob": v.and_then(|v| v.category_prob),
        "relevant": v.and_then(|v| v.relevant),
        "salesiness": v.and_then(|v| v.salesiness),
        "decidedBy": v.map(|v| v.decided_by.clone()),
        "why": v.map(|v| v.why_still_here.clone()),
        "rec": v.map(|v| v.recommendation.clone()),
        "auto": v.map(|v| v.auto_eligible).unwrap_or(false),
        "decision": s.decision(),
        "userDecision": s.user_decision,
        "status": s.status,
    })
}

fn plan_json(items: &[PlanItem]) -> Value {
    let group = |s: &Step| match s {
        Step::OneClick(_) => "oneclick",
        Step::Mailto(_) => "mailto",
        Step::Page(_) => "page",
        Step::Block => "block",
        Step::Sweep => "sweep",
    };
    Value::Array(
        items
            .iter()
            .map(|it| {
                json!({
                    "id": it.sender.id,
                    "address": it.sender.stats.address,
                    "name": it.sender.stats.display_name,
                    "group": group(&it.step),
                    "step": it.step.label(),
                    "target": it.step.target(),
                    "auto": it.auto_eligible,
                    "userChoice": it.sender.user_decision.is_some(),
                    "emails": it.indexed_messages,
                    "note": it.note,
                })
            })
            .collect(),
    )
}

impl Backend {
    pub fn new(db_path: PathBuf, emit: Emit) -> Self {
        Self { db_path, emit, busy: Arc::new(AtomicBool::new(false)) }
    }

    fn reply(&self, id: &Value, r: Result<Value>) {
        let msg = match r {
            Ok(data) => json!({ "type": "reply", "id": id, "ok": true, "data": data }),
            Err(e) => json!({ "type": "reply", "id": id, "ok": false, "error": format!("{e:#}") }),
        };
        (self.emit)(msg);
    }

    /// Run `f` on a worker thread as the single active long job.
    fn job<F>(&self, id: Value, name: &'static str, f: F)
    where
        F: FnOnce(&mut Store, &Emit) -> Result<Value> + Send + 'static,
    {
        if self.busy.swap(true, Ordering::SeqCst) {
            self.reply(&id, Err(anyhow!("Another task is still running. Wait for it to finish.")));
            return;
        }
        let (db, emit, busy) = (self.db_path.clone(), self.emit.clone(), self.busy.clone());
        (emit)(json!({ "type": "job", "job": name, "running": true }));
        std::thread::spawn(move || {
            let r = open(&db).and_then(|mut store| f(&mut store, &emit));
            busy.store(false, Ordering::SeqCst);
            let msg = match r {
                Ok(data) => json!({ "type": "reply", "id": id, "ok": true, "data": data }),
                Err(e) => json!({ "type": "reply", "id": id, "ok": false, "error": format!("{e:#}") }),
            };
            emit(msg);
            emit(json!({ "type": "job", "job": name, "running": false }));
        });
    }

    pub fn handle(&self, raw: &str) {
        let v: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(_) => return,
        };
        let id = v.get("id").cloned().unwrap_or(Value::Null);
        let cmd = v.get("cmd").and_then(Value::as_str).unwrap_or("").to_string();
        let quick = |f: &dyn Fn(&Store) -> Result<Value>| open(&self.db_path).and_then(|s| f(&s));
        match cmd.as_str() {
            // ---- reads
            "state" => self.reply(&id, quick(&|s| self.state(s))),
            "senders" => self.reply(&id, quick(&|s| {
                let (_, acct) = account(s)?;
                Ok(Value::Array(s.senders(acct, "count", usize::MAX >> 1, false)?.iter().map(sender_json).collect()))
            })),
            "plan" => self.reply(&id, quick(&|s| {
                let (_, acct) = account(s)?;
                Ok(plan_json(&plan(s, acct, &selection_from(&v))?))
            })),
            "history" => self.reply(&id, quick(&|s| history(s))),
            "onboardingCopy" => self.reply(&id, Ok(onboarding_copy())),
            "aiConfig" => self.reply(&id, quick(&|s| ai_config(s))),

            // ---- quick writes
            "decide" => self.reply(&id, quick(&|s| {
                let sid = v.get("senderId").and_then(Value::as_i64).context("senderId")?;
                let d = s_opt(&v, "decision").unwrap_or_default();
                let value = match d.as_str() {
                    "unsubscribe" | "block" | "keep" => Some(d.as_str()),
                    "auto" | "" => None,
                    other => bail!("unknown decision {other}"),
                };
                s.set_user_decision(sid, value)?;
                if let Some(sender) = s.sender_by_id(sid)? {
                    if value.is_some() && value != Some("keep") && !matches!(sender.status.as_str(), "active" | "unsubscribed") {
                        s.set_sender_status(sid, "active", None)?;
                    }
                    return Ok(sender_json(&s.sender_by_id(sid)?.unwrap()));
                }
                bail!("sender not found")
            })),
            "aiSet" => self.reply(&id, quick(&|s| {
                let key = s_opt(&v, "key").unwrap_or_default();
                let val = s_opt(&v, "value").unwrap_or_default();
                AiConfig::set(s, &key, &val)?;
                ai_config(s)
            })),
            "aiReset" => self.reply(&id, quick(&|s| {
                AiConfig::reset(s, None)?;
                ai_config(s)
            })),
            "setAppearance" => self.reply(&id, quick(&|s| {
                if let Some(x) = s_opt(&v, "surface") {
                    s.set_setting("ui.surface", if x == "frosted" { "frosted" } else { "liquid" })?;
                }
                if let Some(x) = s_opt(&v, "tone") {
                    s.set_setting("ui.tone", if matches!(x.as_str(), "light" | "dark") { &x } else { "auto" })?;
                }
                Ok(json!({}))
            })),
            "openUrl" => {
                if let Some(u) = s_opt(&v, "url").filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
                    let _ = std::process::Command::new("open").arg(u).status();
                }
                self.reply(&id, Ok(json!({})));
            }
            "forget" => self.reply(&id, quick(&|s| {
                if let Some(email) = s.get_setting(keys::ACCOUNT_EMAIL)? {
                    secrets::delete_gmail_app_password(&email)?;
                }
                secrets::delete_openrouter_key()?;
                Ok(json!({ "revokeAt": onboarding::APP_PASSWORDS_URL }))
            })),

            // ---- onboarding (network, run as jobs so the UI stays responsive)
            "onboardGmail" => {
                let email = s_opt(&v, "email").unwrap_or_default();
                let pw = s_opt(&v, "appPassword").unwrap_or_default();
                self.job(id, "onboard", move |store, _| {
                    let email = onboarding::validate_email(&email).map_err(|e| anyhow!(e))?;
                    let pw = onboarding::normalize_app_password(&pw).map_err(|e| anyhow!(e))?;
                    let check = onboarding::test_gmail(&email, &pw).map_err(|(_, m)| anyhow!(m))?;
                    secrets::set_gmail_app_password(&email, &pw)?;
                    store.set_setting(keys::ACCOUNT_EMAIL, &email)?;
                    store.ensure_account("gmail", &email)?;
                    Ok(json!({ "email": email, "inbox": check.inbox_count }))
                });
            }
            "onboardKey" => {
                let key = s_opt(&v, "key").unwrap_or_default();
                self.job(id, "onboard", move |_, _| {
                    let k = onboarding::check_openrouter_key_format(&key).map_err(|e| anyhow!(e))?;
                    let info = onboarding::test_openrouter(&k)?;
                    secrets::set_openrouter_key(&k)?;
                    Ok(json!({
                        "masked": onboarding::mask_key(&k),
                        "summary": info.summary(),
                        "warnings": onboarding::key_warnings(&info),
                    }))
                });
            }
            "aiTest" => self.job(id, "aiTest", |store, _| ai_test(store)),

            // ---- long jobs
            "scan" => {
                let days = v.get("days").and_then(Value::as_u64).unwrap_or(config::DEFAULT_SCAN_DAYS as u64) as u32;
                let max = v.get("max").and_then(Value::as_u64).unwrap_or(config::DEFAULT_SCAN_MAX as u64) as usize;
                self.job(id, "scan", move |store, emit| {
                    let (email, acct) = account(store)?;
                    let pw = secrets::gmail_app_password(&email)?.context("Gmail App Password missing: reconnect Gmail in Settings.")?;
                    let mut gmail = GmailImap::connect(&email, &pw).map_err(|e| anyhow!(onboarding::explain_imap_error(&e).1))?;
                    let mut progress = |p: Progress| {
                        let (phase, done, total) = match p {
                            Progress::Listed { total } => ("listed", 0, total),
                            Progress::Headers { done, total } => ("headers", done, total),
                            Progress::Bodies { done, total } => ("bodies", done, total),
                            Progress::SentMail => ("sent", 0, 0),
                            Progress::Saving => ("saving", 0, 0),
                        };
                        emit(json!({ "type": "progress", "job": "scan", "phase": phase, "done": done, "total": total }));
                    };
                    let r = run_scan(&mut gmail, store, acct, &ScanOptions { days, max, bodies: true }, &mut progress)?;
                    gmail.logout();
                    let cfg = AiConfig::load(store)?;
                    crate::classify::rescore(store, acct, &cfg)?;
                    Ok(json!({ "messages": r.messages, "senders": r.senders }))
                });
            }
            "classify" => {
                let limit = v.get("limit").and_then(Value::as_u64).unwrap_or(1000) as usize;
                let all = v.get("all").and_then(Value::as_bool).unwrap_or(false);
                self.job(id, "classify", move |store, emit| {
                    let (_, acct) = account(store)?;
                    let key = secrets::openrouter_key()?.context("OpenRouter key missing: add it in AI settings.")?;
                    let cfg = AiConfig::load(store)?;
                    let jev = JevClient::new(&key, &cfg.jev_model);
                    let analyst = cfg.analyst_model.as_ref().map(|m| AnalystClient::new(&key, m));
                    let mut progress = |i: usize, n: usize, addr: &str, r: &std::result::Result<crate::store::VerdictRow, String>| {
                        emit(json!({
                            "type": "progress", "job": "classify", "done": i + 1, "total": n, "address": addr,
                            "rec": r.as_ref().ok().map(|v| v.recommendation.clone()),
                            "error": r.as_ref().err(),
                        }));
                    };
                    let sum = run_batch(store, acct, &cfg, &jev, analyst.as_ref(), limit, all, &mut progress)?;
                    Ok(serde_json::to_value(sum)?)
                });
            }
            "clean" => {
                let sel = selection_from(&v);
                self.job(id, "clean", move |store, emit| {
                    let (email, acct) = account(store)?;
                    let items = plan(store, acct, &sel)?;
                    if items.is_empty() {
                        bail!("Nothing to clean with this selection.");
                    }
                    let pw = secrets::gmail_app_password(&email)?.context("Gmail App Password missing.")?;
                    let mut gmail = GmailImap::connect(&email, &pw).map_err(|e| anyhow!(onboarding::explain_imap_error(&e).1))?;
                    let transport = LiveTransport::new(&email, &pw)?;
                    let total = items.len();
                    let mut on_item = |i: usize, it: &PlanItem, r: &std::result::Result<crate::clean::ItemResult, String>| {
                        emit(json!({
                            "type": "progress", "job": "clean", "done": i + 1, "total": total,
                            "address": it.sender.stats.address, "name": it.sender.stats.display_name,
                            "outcome": r.as_ref().ok().map(|x| x.outcome.clone()),
                            "archived": r.as_ref().ok().map(|x| x.archived),
                            "detail": r.as_ref().ok().and_then(|x| x.detail.clone()),
                            "error": r.as_ref().err(),
                        }));
                    };
                    let sum = run_plan(&items, acct, store, &mut gmail, &transport, &mut on_item)?;
                    gmail.logout();
                    Ok(serde_json::to_value(sum)?)
                });
            }
            "undo" => {
                let run = v.get("runId").and_then(Value::as_i64);
                let sender = v.get("senderId").and_then(Value::as_i64);
                self.job(id, "undo", move |store, _| {
                    let (email, acct) = account(store)?;
                    let filter = match (run, sender) {
                        (Some(r), _) => format!("run_id={r}"),
                        (_, Some(s)) => format!("sender_id={s}"),
                        _ => bail!("nothing selected to undo"),
                    };
                    let actions = store.actions(acct, &format!("{filter} AND kind='archive' AND undone_at IS NULL"), 100_000)?;
                    if actions.is_empty() {
                        bail!("Nothing left to undo there.");
                    }
                    let pw = secrets::gmail_app_password(&email)?.context("Gmail App Password missing.")?;
                    let mut gmail = GmailImap::connect(&email, &pw).map_err(|e| anyhow!(onboarding::explain_imap_error(&e).1))?;
                    let rep = crate::clean::undo(store, &actions, &mut gmail)?;
                    gmail.logout();
                    Ok(json!({ "restored": rep.restored, "expected": rep.expected, "senders": rep.actions }))
                });
            }
            _ => self.reply(&id, Err(anyhow!("unknown command {cmd}"))),
        }
    }

    fn state(&self, s: &Store) -> Result<Value> {
        let email = s.get_setting(keys::ACCOUNT_EMAIL)?;
        let has_pw = match &email {
            Some(e) => secrets::gmail_app_password(e).map(|x| x.is_some()).unwrap_or(false),
            None => false,
        };
        let key = secrets::openrouter_key().ok().flatten();
        let surface = s.setting_or("ui.surface", "liquid")?;
        let tone = s.setting_or("ui.tone", "auto")?;
        let mut out = json!({
            "email": email,
            "gmailReady": has_pw,
            "aiReady": key.is_some(),
            "keyMasked": key.as_deref().map(onboarding::mask_key),
            "surface": surface,
            "tone": tone,
            "dbPath": self.db_path.display().to_string(),
            "busy": self.busy.load(Ordering::SeqCst),
        });
        if let Some(e) = &email {
            let acct = s.ensure_account("gmail", e)?;
            let methods: Vec<Value> = s
                .method_report(acct)?
                .into_iter()
                .map(|(m, sn, msgs, bytes)| json!({ "method": m, "label": UnsubMethod::parse(&m).label(), "senders": sn, "emails": msgs, "bytes": bytes }))
                .collect();
            let c = |cond: &str| s.count_where(acct, cond).unwrap_or(0);
            let totals: (i64, i64) = methods.iter().fold((0, 0), |acc, m| {
                (acc.0 + m["emails"].as_i64().unwrap_or(0), acc.1 + m["bytes"].as_i64().unwrap_or(0))
            });
            out["lastScan"] = json!(s.last_scan_at(acct)?.map(fmt_date));
            out["stats"] = json!({
                "senders": c("1=1"),
                "emails": totals.0,
                "bytes": totals.1,
                "classified": c("classified_at IS NOT NULL"),
                "unsubscribe": c("coalesce(user_decision, recommendation)='unsubscribe' AND status='active'"),
                "block": c("coalesce(user_decision, recommendation)='block' AND status='active'"),
                "review": c("coalesce(user_decision, recommendation)='review' AND status='active'"),
                "keep": c("coalesce(user_decision, recommendation)='keep'"),
                "auto": c("auto_eligible=1 AND status='active' AND user_decision IS NULL"),
                "suspect": c("safety='suspect'"),
                "locked": c("never_touch=1"),
                "unsubscribed": c("status='unsubscribed'"),
                "needsUser": c("status='needs_user'"),
                "blocked": c("status IN ('blocked','ignored_unsub')"),
                "failed": c("status='unsub_failed'"),
            });
            out["methods"] = Value::Array(methods);
            let archived: i64 = s.actions(acct, "kind='archive' AND undone_at IS NULL", 100_000)?.iter().map(|a| a.message_count).sum();
            let freed: i64 = s.actions(acct, "kind='archive' AND undone_at IS NULL", 100_000)?.iter().map(|a| a.bytes).sum();
            out["cleaned"] = json!({ "archived": archived, "bytes": freed });
        }
        Ok(out)
    }
}

fn history(s: &Store) -> Result<Value> {
    let (_, acct) = account(s)?;
    let actions = s.actions(acct, "1=1", 2000)?;
    let attempts = s.attempts(acct, 2000)?;
    let mut runs: std::collections::BTreeMap<i64, Value> = Default::default();
    for a in &actions {
        let r = a.run_id.unwrap_or(0);
        let e = runs.entry(r).or_insert_with(|| json!({ "runId": r, "date": fmt_date(a.created_at), "archived": 0, "undoable": 0, "senders": [] }));
        e["archived"] = json!(e["archived"].as_i64().unwrap_or(0) + a.message_count);
        if a.undone_at.is_none() {
            e["undoable"] = json!(e["undoable"].as_i64().unwrap_or(0) + a.message_count);
        }
        e["senders"].as_array_mut().unwrap().push(json!({
            "address": a.address, "emails": a.message_count, "undone": a.undone_at.is_some(), "senderId": a.sender_id,
        }));
    }
    let attempts: Vec<Value> = attempts
        .iter()
        .map(|a| json!({
            "runId": a.run_id, "date": fmt_date(a.attempted_at), "address": a.address, "method": a.method,
            "outcome": a.outcome, "http": a.http_status, "detail": a.detail, "target": a.target,
        }))
        .collect();
    Ok(json!({ "runs": runs.into_values().rev().collect::<Vec<_>>(), "attempts": attempts }))
}

fn ai_config(s: &Store) -> Result<Value> {
    let cfg = AiConfig::load(s)?;
    let fields: Vec<Value> = aiconfig::FIELDS
        .iter()
        .map(|f| json!({ "key": f.key, "value": cfg.get(f.key), "help": f.help, "isDefault": cfg.is_default(f.key) }))
        .collect();
    let key = secrets::openrouter_key().ok().flatten();
    Ok(json!({ "fields": fields, "keyMasked": key.as_deref().map(onboarding::mask_key) }))
}

fn ai_test(s: &Store) -> Result<Value> {
    let key = secrets::openrouter_key()?.context("OpenRouter key missing")?;
    let cfg = AiConfig::load(s)?;
    let key_check = onboarding::test_openrouter(&key)
        .map(|i| json!({ "ok": true, "msg": i.summary(), "warnings": onboarding::key_warnings(&i) }))
        .unwrap_or_else(|e| json!({ "ok": false, "msg": format!("{e:#}") }));
    let jev = JevClient::new(&key, &cfg.jev_model)
        .ping()
        .map(|d| json!({ "ok": true, "msg": format!("{} answered · ${:.6}", cfg.jev_model, d.cost) }))
        .unwrap_or_else(|e| json!({ "ok": false, "msg": format!("{e:#}") }));
    let analyst = match &cfg.analyst_model {
        None => json!({ "ok": true, "msg": "disabled" }),
        Some(m) => AnalystClient::new(&key, m)
            .ping()
            .map(|c| json!({ "ok": true, "msg": format!("{m} ok · ${:.6}", c.cost) }))
            .unwrap_or_else(|e| json!({ "ok": false, "msg": format!("{e:#}") })),
    };
    Ok(json!({ "key": key_check, "jev": jev, "analyst": analyst }))
}

fn onboarding_copy() -> Value {
    let c = |x: &onboarding::StepCopy| json!({ "title": x.title, "body": x.body, "link": x.link.map(|(l, u)| json!({ "label": l, "url": u })) });
    json!({
        "steps": onboarding::STEPS.iter().map(c).collect::<Vec<_>>(),
        "openrouterGuide": onboarding::OPENROUTER_GUIDE.iter().map(c).collect::<Vec<_>>(),
    })
}
