//! The GUI bridge: JSON commands in, JSON replies out (no window, no network).

use macsweep::app::backend::Backend;
use macsweep::store::{SenderStats, Store, VerdictRow};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn setup() -> (tempfile::TempDir, Backend, Arc<Mutex<Vec<Value>>>) {
    // Keep the test away from the real Keychain.
    std::env::set_var("MACSWEEP_APP_PASSWORD", "abcdefghijklmnop");
    std::env::set_var("OPENROUTER_API_KEY", "sk-or-v1-test-test-test-test");
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.sqlite");
    let mut store = Store::open(&db).unwrap();
    store.set_setting("account.email", "me@gmail.com").unwrap();
    let acct = store.ensure_account("gmail", "me@gmail.com").unwrap();
    store
        .replace_sender_stats(acct, &[SenderStats {
            address: "promo@shop.com".into(),
            domain: "shop.com".into(),
            msg_count: 9,
            unsub_method: "oneclick".into(),
            unsub_target: Some("https://shop.com/u".into()),
            safety: "safe".into(),
            safety_reason: "ok".into(),
            ..Default::default()
        }])
        .unwrap();
    let id = store.senders(acct, "count", 10, false).unwrap()[0].id;
    store.save_verdict(id, &VerdictRow { recommendation: "unsubscribe".into(), why_still_here: "x".into(), auto_eligible: true, ..Default::default() }).unwrap();
    let out = Arc::new(Mutex::new(vec![]));
    let sink = out.clone();
    let b = Backend::new(db, Arc::new(move |v| sink.lock().unwrap().push(v)));
    (dir, b, out)
}

fn reply(out: &Arc<Mutex<Vec<Value>>>, id: i64) -> Value {
    out.lock().unwrap().iter().find(|v| v["type"] == "reply" && v["id"] == id).cloned().expect("reply")
}

#[test]
fn state_senders_plan_decide() {
    let (_d, b, out) = setup();
    b.handle(&json!({"id": 1, "cmd": "state"}).to_string());
    let st = reply(&out, 1);
    assert_eq!(st["ok"], true, "{st}");
    assert_eq!(st["data"]["email"], "me@gmail.com");
    assert_eq!(st["data"]["gmailReady"], true);
    assert_eq!(st["data"]["stats"]["unsubscribe"], 1);
    assert_eq!(st["data"]["stats"]["auto"], 1);

    b.handle(&json!({"id": 2, "cmd": "senders"}).to_string());
    let s = reply(&out, 2);
    let sid = s["data"][0]["id"].as_i64().unwrap();
    assert_eq!(s["data"][0]["decision"], "unsubscribe");

    b.handle(&json!({"id": 3, "cmd": "plan"}).to_string());
    assert_eq!(reply(&out, 3)["data"][0]["group"], "oneclick");

    b.handle(&json!({"id": 4, "cmd": "decide", "senderId": sid, "decision": "keep"}).to_string());
    assert_eq!(reply(&out, 4)["data"]["decision"], "keep");
    b.handle(&json!({"id": 5, "cmd": "plan"}).to_string());
    assert_eq!(reply(&out, 5)["data"].as_array().unwrap().len(), 0);

    b.handle(&json!({"id": 6, "cmd": "aiSet", "key": "max_cost_per_run", "value": "0.2"}).to_string());
    let ai = reply(&out, 6);
    assert!(ai["data"]["fields"].as_array().unwrap().iter().any(|f| f["key"] == "max_cost_per_run" && f["value"] == "0.2"));
    b.handle(&json!({"id": 7, "cmd": "aiSet", "key": "max_cost_per_run", "value": "nope"}).to_string());
    assert_eq!(reply(&out, 7)["ok"], false);

    b.handle(&json!({"id": 8, "cmd": "onboardingCopy"}).to_string());
    assert!(reply(&out, 8)["data"]["openrouterGuide"].as_array().unwrap().len() == 3);

    b.handle(&json!({"id": 9, "cmd": "history"}).to_string());
    assert_eq!(reply(&out, 9)["data"]["runs"].as_array().unwrap().len(), 0);

    b.handle(&json!({"id": 10, "cmd": "nonsense"}).to_string());
    assert_eq!(reply(&out, 10)["ok"], false);
}
