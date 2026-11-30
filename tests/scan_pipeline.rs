//! End-to-end scan with a fake mailbox: headers → SQLite → sender aggregates.

use anyhow::Result;
use macsweep::mail::{MailSource, RawMessage};
use macsweep::scan::{run_scan, ScanOptions};
use macsweep::store::Store;
use std::collections::HashSet;

struct FakeMail {
    msgs: Vec<(u32, String, String, bool)>, // uid, header, html body, seen
    promotions: HashSet<u32>,
    sent: HashSet<String>,
}

fn header(from: &str, subject: &str, date: &str, extra: &str) -> String {
    format!(
        "From: {from}\r\nSubject: {subject}\r\nDate: {date}\r\nMessage-ID: <{subject}@x>\r\n\
Authentication-Results: mx.google.com; dkim=pass header.i=@x; spf=pass\r\n{extra}\r\n"
    )
}

impl MailSource for FakeMail {
    fn inbox_uids_since(&mut self, _days: u32, max: usize) -> Result<(u32, Vec<u32>)> {
        let mut u: Vec<u32> = self.msgs.iter().map(|m| m.0).collect();
        u.sort();
        let start = u.len().saturating_sub(max);
        Ok((7, u[start..].to_vec()))
    }
    fn category_uids(&mut self, category: &str) -> Result<HashSet<u32>> {
        Ok(if category == "promotions" { self.promotions.clone() } else { HashSet::new() })
    }
    fn fetch_headers(&mut self, uids: &[u32]) -> Result<Vec<RawMessage>> {
        Ok(self
            .msgs
            .iter()
            .filter(|m| uids.contains(&m.0))
            .map(|m| RawMessage { uid: m.0, seen: m.3, flagged: false, answered: false, size: 1000, header: m.1.clone().into_bytes() })
            .collect())
    }
    fn fetch_bodies(&mut self, uids: &[u32]) -> Result<Vec<(u32, Vec<u8>)>> {
        Ok(self
            .msgs
            .iter()
            .filter(|m| uids.contains(&m.0))
            .map(|m| {
                let full = format!("{}\r\nContent-Type: text/html\r\n\r\n{}", m.1.trim_end_matches("\r\n"), m.2);
                (m.0, full.into_bytes())
            })
            .collect())
    }
    fn sent_recipients(&mut self, _days: u32) -> Result<HashSet<String>> {
        Ok(self.sent.clone())
    }
}

fn fixture() -> FakeMail {
    let shop = "\"Shop\" <deals@mail.shop.com>";
    let one_click = "List-Unsubscribe: <https://mail.shop.com/u?x=1>, <mailto:u@mail.shop.com>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n";
    let mut msgs = vec![];
    for i in 1..=6u32 {
        msgs.push((i, header(shop, &format!("Sale {i}"), &format!("Mon, {i} Sep 2025 10:00:00 +0000"), one_click), "<p>Deals</p>".into(), i == 1));
    }
    msgs.push((10, header("News <hi@news.example.org>", "Weekly digest", "Mon, 1 Sep 2025 10:00:00 +0000", ""),
        r#"<p>Read</p><a href="https://news.example.org/prefs?id=1">Manage preferences</a>"#.into(), true));
    msgs.push((11, header("Bank <alerts@bank.com.my>", "Your OTP is 123456", "Mon, 1 Sep 2025 10:00:00 +0000", ""), "<p>OTP</p>".into(), true));
    msgs.push((12, header("Alice <alice@friend.com>", "lunch?", "Mon, 1 Sep 2025 10:00:00 +0000", ""), "<p>hi</p>".into(), true));
    msgs.push((13, header("Spammy <win@prize.biz>", "You won", "Mon, 1 Sep 2025 10:00:00 +0000",
        "List-Unsubscribe: <https://tracker.evil.ru/u>\r\n").replace("dkim=pass header.i=@x; spf=pass", "dkim=fail; spf=softfail"), "".into(), false));
    FakeMail { msgs, promotions: (1..=6).collect(), sent: ["alice@friend.com".to_string()].into() }
}

#[test]
fn scan_builds_sender_aggregates() {
    let mut store = Store::open_in_memory().unwrap();
    let acct = store.ensure_account("gmail", "me@gmail.com").unwrap();
    let mut src = fixture();
    let mut events = vec![];
    let r = run_scan(&mut src, &mut store, acct, &ScanOptions { days: 365, max: 5000, bodies: true }, &mut |p| events.push(p)).unwrap();
    assert_eq!(r.messages, 10);
    assert_eq!(r.senders, 5);
    assert!(!events.is_empty());

    let senders = store.senders(acct, "count", 50, false).unwrap();
    let get = |a: &str| senders.iter().find(|s| s.stats.address == a).unwrap().stats.clone();

    let shop = get("deals@mail.shop.com");
    assert_eq!(shop.msg_count, 6);
    assert_eq!(shop.unread_count, 5);
    assert_eq!(shop.unsub_method, "oneclick");
    assert_eq!(shop.safety, "safe");
    assert_eq!(shop.gmail_category.as_deref(), Some("promotions"));
    assert!(!shop.never_touch);
    assert_eq!(shop.sample_snippet.as_deref(), Some("Deals"));

    let news = get("hi@news.example.org");
    assert_eq!(news.unsub_method, "body_link");
    assert_eq!(news.unsub_target.as_deref(), Some("https://news.example.org/prefs?id=1"));

    let bank = get("alerts@bank.com.my");
    assert!(bank.never_touch, "OTP sender must be locked");
    assert_eq!(bank.unsub_method, "none");

    let alice = get("alice@friend.com");
    assert!(alice.never_touch && alice.you_wrote_to);

    let spam = get("win@prize.biz");
    assert_eq!(spam.safety, "suspect");

    let report = store.method_report(acct).unwrap();
    assert_eq!(report.iter().map(|r| r.1).sum::<i64>(), 5);
}

#[test]
fn rescan_keeps_verdicts_and_prunes_moved_mail() {
    let mut store = Store::open_in_memory().unwrap();
    let acct = store.ensure_account("gmail", "me@gmail.com").unwrap();
    let opts = ScanOptions { days: 365, max: 5000, bodies: false };
    run_scan(&mut fixture(), &mut store, acct, &opts, &mut |_| {}).unwrap();

    let shop = store.senders(acct, "count", 1, false).unwrap().remove(0);
    let v = macsweep::store::VerdictRow { category: Some("marketing".into()), why_still_here: "x".into(), recommendation: "unsubscribe".into(), ..Default::default() };
    store.save_verdict(shop.id, &v).unwrap();

    // Two Shop emails were archived elsewhere; Alice's thread is gone.
    let mut src = fixture();
    src.msgs.retain(|m| m.0 != 1 && m.0 != 2 && m.0 != 12);
    run_scan(&mut src, &mut store, acct, &opts, &mut |_| {}).unwrap();

    let after = store.senders(acct, "count", 50, false).unwrap();
    let shop2 = after.iter().find(|s| s.stats.address == "deals@mail.shop.com").unwrap();
    assert_eq!(shop2.stats.msg_count, 4);
    assert_eq!(shop2.verdict.as_ref().unwrap().recommendation, "unsubscribe");
    assert!(after.iter().all(|s| s.stats.address != "alice@friend.com"));
    assert_eq!(store.senders(acct, "count", 50, true).unwrap().len(), 3, "unclassified filter");
}
