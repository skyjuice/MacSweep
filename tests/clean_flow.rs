//! plan → execute → follow-up → undo, against a fake mailbox and fake unsubscribe transport.

use anyhow::Result;
use macsweep::clean::{execute, plan, undo, Selection, Step, UnsubTransport};
use macsweep::mail::{InboxMsg, MailActions};
use macsweep::store::{MessageRow, SenderStats, Store, VerdictRow};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct FakeGmail {
    inbox: HashMap<String, Vec<InboxMsg>>,
    archived: HashMap<String, Vec<InboxMsg>>,
}

impl MailActions for FakeGmail {
    fn inbox_messages_from(&mut self, address: &str) -> Result<Vec<InboxMsg>> {
        Ok(self.inbox.get(address).cloned().unwrap_or_default())
    }
    fn archive(&mut self, uids: &[u32]) -> Result<()> {
        for (addr, msgs) in self.inbox.iter_mut() {
            let (moved, kept): (Vec<_>, Vec<_>) = msgs.drain(..).partition(|m| uids.contains(&m.uid));
            *msgs = kept;
            self.archived.entry(addr.clone()).or_default().extend(moved);
        }
        Ok(())
    }
    fn restore_to_inbox(&mut self, address: &str, ids: &HashSet<String>) -> Result<usize> {
        let arch = self.archived.entry(address.to_string()).or_default();
        let (back, stay): (Vec<_>, Vec<_>) =
            arch.drain(..).partition(|m| m.message_id.as_ref().map(|i| ids.contains(i)).unwrap_or(false));
        *arch = stay;
        let n = back.len();
        self.inbox.entry(address.to_string()).or_default().extend(back);
        Ok(n)
    }
}

#[derive(Default)]
struct FakeTransport {
    posts: RefCell<Vec<String>>,
    mails: RefCell<Vec<(String, String)>>,
    fail_post: bool,
}

impl UnsubTransport for FakeTransport {
    fn one_click(&self, url: &str) -> Result<u16> {
        self.posts.borrow_mut().push(url.to_string());
        Ok(if self.fail_post { 500 } else { 200 })
    }
    fn send_mail(&self, to: &str, subject: &str, _body: &str) -> Result<()> {
        self.mails.borrow_mut().push((to.to_string(), subject.to_string()));
        Ok(())
    }
}

fn msg(uid: u32, flagged: bool) -> InboxMsg {
    InboxMsg { uid, message_id: Some(format!("id-{uid}@x")), flagged, size: 1000 }
}

fn stats(addr: &str, method: &str, target: &str, safety: &str, never_touch: bool) -> SenderStats {
    SenderStats {
        address: addr.into(),
        domain: addr.split('@').nth(1).unwrap().into(),
        msg_count: 3,
        unsub_method: method.into(),
        unsub_target: Some(target.into()).filter(|t: &String| !t.is_empty()),
        safety: safety.into(),
        safety_reason: "test".into(),
        never_touch,
        ..Default::default()
    }
}

fn setup() -> (Store, i64) {
    let mut store = Store::open_in_memory().unwrap();
    let acct = store.ensure_account("gmail", "me@gmail.com").unwrap();
    let all = vec![
        stats("promo@shop.com", "oneclick", "https://shop.com/u", "safe", false),
        stats("news@letter.com", "mailto", "mailto:leave@letter.com?subject=bye", "safe", false),
        stats("deals@page.com", "body_link", "https://page.com/unsub", "safe", false),
        stats("x@spam.biz", "oneclick", "https://spam.biz/u", "suspect", false),
        stats("bank@bank.my", "none", "", "safe", true),
    ];
    store.replace_sender_stats(acct, &all).unwrap();
    let rows: Vec<MessageRow> = all
        .iter()
        .enumerate()
        .map(|(i, s)| MessageRow {
            folder: "INBOX".into(),
            uid: i as u32 * 10 + 1,
            from_addr: s.address.clone(),
            from_domain: s.domain.clone(),
            date: 1_700_000_000,
            ..Default::default()
        })
        .collect();
    store.upsert_messages(acct, &rows).unwrap();
    for s in store.senders(acct, "count", 50, false).unwrap() {
        let rec = if s.stats.address.starts_with("bank") { "keep" } else { "unsubscribe" };
        let v = VerdictRow { recommendation: rec.into(), auto_eligible: s.stats.address == "promo@shop.com", why_still_here: "t".into(), ..Default::default() };
        store.save_verdict(s.id, &v).unwrap();
    }
    (store, acct)
}

fn gmail() -> FakeGmail {
    let mut g = FakeGmail::default();
    g.inbox.insert("promo@shop.com".into(), vec![msg(1, false), msg(2, false), msg(3, true)]);
    g.inbox.insert("news@letter.com".into(), vec![msg(11, false)]);
    g.inbox.insert("deals@page.com".into(), vec![msg(21, false)]);
    g.inbox.insert("x@spam.biz".into(), vec![msg(31, false)]);
    g.inbox.insert("bank@bank.my".into(), vec![msg(41, false)]);
    g
}

#[test]
fn full_clean_then_undo() {
    let (store, acct) = setup();
    let items = plan(&store, acct, &Selection::default()).unwrap();
    let by = |a: &str| items.iter().find(|i| i.sender.stats.address == a).map(|i| i.step.clone());
    assert_eq!(items.len(), 4, "bank is locked");
    assert_eq!(items[0].sender.stats.address, "promo@shop.com", "auto-eligible first");
    assert_eq!(by("promo@shop.com"), Some(Step::OneClick("https://shop.com/u".into())));
    assert_eq!(by("news@letter.com"), Some(Step::Mailto("mailto:leave@letter.com?subject=bye".into())));
    assert_eq!(by("deals@page.com"), Some(Step::Page("https://page.com/unsub".into())));
    assert_eq!(by("x@spam.biz"), Some(Step::Block), "suspect is never clicked");

    let auto = plan(&store, acct, &Selection { auto_only: true, ..Default::default() }).unwrap();
    assert_eq!(auto.len(), 1);

    let mut g = gmail();
    let t = FakeTransport::default();
    let run = store.start_run(acct, "clean", false).unwrap();
    let mut outcomes = HashMap::new();
    for it in &items {
        let r = execute(it, run, acct, &store, &mut g, &t).unwrap();
        outcomes.insert(it.sender.stats.address.clone(), r);
    }
    assert_eq!(*t.posts.borrow(), vec!["https://shop.com/u"], "spam.biz never POSTed");
    assert_eq!(*t.mails.borrow(), vec![("leave@letter.com".to_string(), "bye".to_string())]);

    let promo = &outcomes["promo@shop.com"];
    assert_eq!((promo.outcome.as_str(), promo.archived, promo.skipped_starred), ("unsubscribed", 2, 1));
    assert_eq!(outcomes["news@letter.com"].outcome, "requested");
    assert_eq!(outcomes["deals@page.com"].outcome, "needs_user");
    assert_eq!(outcomes["deals@page.com"].page_url.as_deref(), Some("https://page.com/unsub"));
    assert_eq!(outcomes["x@spam.biz"].outcome, "blocked");
    assert_eq!(g.inbox["promo@shop.com"], vec![msg(3, true)], "starred stays");
    assert_eq!(g.inbox["bank@bank.my"].len(), 1, "locked sender untouched");

    let status = |a: &str| store.find_senders(acct, a).unwrap()[0].status.clone();
    assert_eq!(status("promo@shop.com"), "unsubscribed");
    assert_eq!(status("deals@page.com"), "needs_user");
    assert_eq!(status("x@spam.biz"), "blocked");
    assert!(store.unsub_mailto_addresses(acct).unwrap().contains("leave@letter.com"));

    // Nothing new arrived → next plan is empty.
    assert!(plan(&store, acct, &Selection::default()).unwrap().is_empty());

    // Undo the run: mail comes back, senders become `keep`.
    let actions = store.actions(acct, &format!("run_id={run}"), 100).unwrap();
    assert_eq!(actions.len(), 4);
    let rep = undo(&store, &actions, &mut g).unwrap();
    assert_eq!((rep.actions, rep.restored, rep.expected), (4, 5, 5));
    assert_eq!(g.inbox["promo@shop.com"].len(), 3);
    assert_eq!(store.find_senders(acct, "promo@shop.com").unwrap()[0].user_decision.as_deref(), Some("keep"));
    // Undo is idempotent.
    let again = undo(&store, &store.actions(acct, &format!("run_id={run}"), 100).unwrap(), &mut g).unwrap();
    assert_eq!(again.actions, 0);
}

#[test]
fn failed_one_click_still_archives_and_is_recorded() {
    let (store, acct) = setup();
    let items = plan(&store, acct, &Selection { include: vec!["shop.com".into()], ..Default::default() }).unwrap();
    assert_eq!(items.len(), 1);
    let mut g = gmail();
    let t = FakeTransport { fail_post: true, ..Default::default() };
    let run = store.start_run(acct, "clean", false).unwrap();
    let r = execute(&items[0], run, acct, &store, &mut g, &t).unwrap();
    assert_eq!(r.outcome, "failed");
    assert_eq!(r.archived, 2);
    let att = store.attempts(acct, 10).unwrap();
    assert_eq!((att[0].outcome.as_str(), att[0].http_status), ("failed", Some(500)));
    assert_eq!(store.find_senders(acct, "shop.com").unwrap()[0].status, "unsub_failed");
}
