//! Read-only inbox scan: headers → SQLite → per-sender aggregates with unsubscribe method,
//! safety and never-touch locks. No AI here; see `classify`.

use crate::mail::parse::{parse_body_sample, parse_header_block, BodySample};
use crate::mail::MailSource;
use crate::safety::{self, AuthResults};
use crate::store::{MessageRow, SenderStats, Store};
use crate::unsub::{choose_method, is_one_click, parse_list_unsubscribe};
use anyhow::Result;
use std::collections::{HashMap, HashSet};

pub const INBOX: &str = "INBOX";
const GMAIL_CATEGORIES: &[&str] = &["promotions", "social", "updates", "forums"];

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub days: u32,
    pub max: usize,
    /// Fetch the latest message body per sender (snippet + body unsubscribe link).
    pub bodies: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    Listed { total: usize },
    Headers { done: usize, total: usize },
    Bodies { done: usize, total: usize },
    SentMail,
    Saving,
}

#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub messages: usize,
    pub senders: usize,
    pub unparsable: usize,
    pub pruned: usize,
}

pub fn run_scan(
    src: &mut dyn MailSource,
    store: &mut Store,
    account_id: i64,
    opts: &ScanOptions,
    progress: &mut dyn FnMut(Progress),
) -> Result<ScanReport> {
    let scan_id = store.start_scan(account_id)?;
    let result = scan_inner(src, store, account_id, opts, progress);
    match &result {
        Ok(r) => store.finish_scan(scan_id, r.messages, r.senders, None)?,
        Err(e) => store.finish_scan(scan_id, 0, 0, Some(&format!("{e:#}")))?,
    }
    result
}

fn scan_inner(
    src: &mut dyn MailSource,
    store: &mut Store,
    account_id: i64,
    opts: &ScanOptions,
    progress: &mut dyn FnMut(Progress),
) -> Result<ScanReport> {
    let (validity, uids) = src.inbox_uids_since(opts.days, opts.max)?;
    progress(Progress::Listed { total: uids.len() });

    let mut category_of: HashMap<u32, &'static str> = HashMap::new();
    for cat in GMAIL_CATEGORIES {
        for uid in src.category_uids(cat)? {
            category_of.entry(uid).or_insert(cat);
        }
    }

    let mut rows = Vec::with_capacity(uids.len());
    let mut unparsable = 0;
    const STEP: usize = 500;
    for (i, chunk) in uids.chunks(STEP).enumerate() {
        for raw in src.fetch_headers(chunk)? {
            let Some(h) = parse_header_block(&raw.header) else {
                unparsable += 1;
                continue;
            };
            rows.push(MessageRow {
                folder: INBOX.into(),
                uid_validity: validity,
                uid: raw.uid,
                message_id: h.message_id,
                from_addr: h.from_addr,
                from_name: h.from_name,
                from_domain: h.from_domain,
                subject: h.subject,
                date: h.date,
                size_bytes: raw.size,
                seen: raw.seen,
                flagged: raw.flagged,
                answered: raw.answered,
                gmail_category: Some(category_of.get(&raw.uid).copied().unwrap_or("primary").to_string()),
                list_unsub_raw: h.list_unsub_raw,
                list_unsub_post: h.list_unsub_post,
                auth_dkim: h.auth.dkim,
                auth_spf: h.auth.spf,
                auth_dmarc: h.auth.dmarc,
            });
        }
        progress(Progress::Headers { done: ((i + 1) * STEP).min(uids.len()), total: uids.len() });
    }
    store.upsert_messages(account_id, &rows)?;
    let pruned = store.prune_messages_not_in(account_id, INBOX, validity, &uids)?;
    let all = store.messages(account_id)?;

    // One sample body per sender: the latest message (best snippet, current footer).
    let mut samples: HashMap<String, BodySample> = HashMap::new();
    if opts.bodies {
        let mut latest: HashMap<&str, (i64, u32)> = HashMap::new();
        for m in &all {
            let e = latest.entry(m.from_addr.as_str()).or_insert((m.date, m.uid));
            if m.date >= e.0 {
                *e = (m.date, m.uid);
            }
        }
        let addr_of: HashMap<u32, String> = latest.iter().map(|(a, (_, u))| (*u, a.to_string())).collect();
        let mut want: Vec<u32> = addr_of.keys().copied().collect();
        want.sort_unstable();
        let total = want.len();
        for (i, chunk) in want.chunks(100).enumerate() {
            for (uid, bytes) in src.fetch_bodies(chunk)? {
                if let Some(addr) = addr_of.get(&uid) {
                    samples.insert(addr.clone(), parse_body_sample(&bytes));
                }
            }
            progress(Progress::Bodies { done: ((i + 1) * 100).min(total), total });
        }
    }

    progress(Progress::SentMail);
    let mut sent = src.sent_recipients(opts.days.max(365))?;
    // Unsubscribe emails we sent ourselves don't mean "you wrote to them".
    for a in store.unsub_mailto_addresses(account_id)? {
        sent.remove(&a);
    }
    store.replace_sent_recipients(account_id, &sent)?;

    progress(Progress::Saving);
    let stats = aggregate(&all, &samples, &sent);
    store.replace_sender_stats(account_id, &stats)?;
    Ok(ScanReport { messages: all.len(), senders: stats.len(), unparsable, pruned })
}

/// Pure aggregation: messages → one `SenderStats` per From address.
pub fn aggregate(
    messages: &[MessageRow],
    samples: &HashMap<String, BodySample>,
    sent: &HashSet<String>,
) -> Vec<SenderStats> {
    let mut by_sender: HashMap<&str, Vec<&MessageRow>> = HashMap::new();
    for m in messages {
        by_sender.entry(m.from_addr.as_str()).or_default().push(m);
    }
    let mut out: Vec<SenderStats> = by_sender
        .into_iter()
        .map(|(addr, mut msgs)| {
            msgs.sort_by_key(|m| m.date);
            let latest = *msgs.last().unwrap();
            let n = msgs.len() as u32;
            let seen = msgs.iter().filter(|m| m.seen).count() as u32;
            let replied = msgs.iter().filter(|m| m.answered).count() as u32;
            let flagged = msgs.iter().filter(|m| m.flagged).count() as u32;
            let transactional = msgs.iter().filter(|m| safety::looks_transactional(&m.subject)).count();
            let transactional_ratio = transactional as f64 / n as f64;

            let mut cat_counts: HashMap<&str, usize> = HashMap::new();
            for m in &msgs {
                if let Some(c) = m.gmail_category.as_deref() {
                    *cat_counts.entry(c).or_default() += 1;
                }
            }
            let gmail_category = cat_counts.into_iter().max_by_key(|(c, k)| (*k, *c)).map(|(c, _)| c.to_string());

            // Unsubscribe method from the most recent message that advertises one.
            let with_header = msgs.iter().rev().find(|m| m.list_unsub_raw.is_some());
            let sample = samples.get(addr);
            let (method, target) = match with_header {
                Some(m) => choose_method(
                    &parse_list_unsubscribe(m.list_unsub_raw.as_deref().unwrap()),
                    is_one_click(m.list_unsub_post.as_deref()),
                    sample.and_then(|s| s.body_unsub_url.as_deref()),
                ),
                None => choose_method(&Default::default(), false, sample.and_then(|s| s.body_unsub_url.as_deref())),
            };
            let auth_src = with_header.copied().unwrap_or(latest);
            let auth = AuthResults { dkim: auth_src.auth_dkim, spf: auth_src.auth_spf, dmarc: auth_src.auth_dmarc };
            let (safety, safety_reason) = safety::assess(&latest.from_domain, auth, target.as_deref());

            let you_wrote_to = sent.contains(addr);
            let never_touch_reason = if you_wrote_to {
                Some("you have emailed this address".to_string())
            } else if replied > 0 {
                Some(format!("you replied {replied}×"))
            } else if flagged > 0 {
                Some(format!("you starred {flagged} email(s)"))
            } else if transactional_ratio >= 0.5 {
                Some("mostly receipts/OTP/account mail".to_string())
            } else {
                None
            };

            SenderStats {
                address: addr.to_string(),
                domain: latest.from_domain.clone(),
                display_name: msgs.iter().rev().find_map(|m| m.from_name.clone()),
                msg_count: n,
                unread_count: n - seen,
                read_rate: seen as f64 / n as f64,
                total_bytes: msgs.iter().map(|m| m.size_bytes as u64).sum(),
                first_seen: msgs.first().unwrap().date,
                last_seen: latest.date,
                last_opened: msgs.iter().rev().find(|m| m.seen).map(|m| m.date),
                replied_count: replied,
                flagged_count: flagged,
                you_wrote_to,
                transactional_ratio,
                gmail_category,
                unsub_method: method.as_str().to_string(),
                unsub_target: target,
                safety: safety.as_str().to_string(),
                safety_reason,
                never_touch: never_touch_reason.is_some(),
                never_touch_reason,
                sample_snippet: sample.map(|s| s.snippet.clone()).filter(|s| !s.is_empty()),
                body_unsub_url: sample.and_then(|s| s.body_unsub_url.clone()),
            }
        })
        .collect();
    out.sort_by(|a, b| b.msg_count.cmp(&a.msg_count).then(a.address.cmp(&b.address)));
    out
}
