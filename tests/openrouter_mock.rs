//! Jev + analyst clients against a local mock OpenRouter (no network, no key).

use macsweep::ai::analyst::AnalystClient;
use macsweep::ai::config::AiConfig;
use macsweep::ai::jev::JevClient;
use macsweep::classify::Classifier;
use macsweep::store::{Sender, SenderStats};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

type RequestLog = Arc<Mutex<Vec<(String, String)>>>;

/// Serves canned JSON by path; records request bodies.
fn mock(jev_body: &'static str, chat_body: &'static str) -> (String, RequestLog) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(vec![]));
    let log2 = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut len = 0;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h == "\r\n" || h.is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            log2.lock().unwrap().push((path.clone(), String::from_utf8_lossy(&body).to_string()));
            let resp = if path.contains("decisions") { jev_body } else { chat_body };
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", resp.len(), resp).unwrap();
        }
    });
    (addr, log)
}

fn sender() -> Sender {
    Sender {
        id: 1,
        status: "active".into(),
        verdict: None,
        user_decision: None,
        acted_at: None,
        stats: SenderStats {
            address: "deals@mail.shop.com".into(),
            domain: "mail.shop.com".into(),
            msg_count: 40,
            unread_count: 40,
            unsub_method: "oneclick".into(),
            safety: "safe".into(),
            ..Default::default()
        },
    }
}

#[test]
fn jev_unsure_escalates_to_analyst() {
    // Category too close → analyst decides and writes the reason.
    let (base, log) = mock(
        r#"{"answers":{"category":{"type":"choice","choice":"marketing","probabilities":{"marketing":0.48,"newsletter":0.42,"social":0.1}},
             "relevant":{"type":"noul","noul":0.2},"salesiness":{"type":"score","score":2.1}},"usage":{"cost":0.00003}}"#,
        r#"{"choices":[{"message":{"content":"{\"category\":\"marketing\",\"relevant\":0.05,\"salesiness\":2.5,\"reason\":\"Daily promos you never open.\"}"}}],"usage":{"cost":0.0002}}"#,
    );
    std::env::set_var("MACSWEEP_OPENROUTER_BASE", &base);
    let jev = JevClient::new("sk-or-test", "typesafe/jev-1.13");
    let analyst = AnalystClient::new("sk-or-test", "cheap/model");
    let out = Classifier { jev: &jev, analyst: Some(&analyst), cfg: &AiConfig::default() }.classify(&sender(), &["50% off".into()]).unwrap();

    assert!(out.escalated.is_some());
    assert_eq!(out.row.decided_by, "jev+analyst");
    assert_eq!(out.row.category.as_deref(), Some("marketing"));
    assert_eq!(out.row.relevant, Some(0.05));
    assert_eq!(out.row.recommendation, "unsubscribe");
    assert!(out.row.why_still_here.ends_with("Daily promos you never open."), "{}", out.row.why_still_here);
    assert!((out.row.ai_cost - 0.00023).abs() < 1e-9);

    let reqs = log.lock().unwrap();
    assert_eq!(reqs[0].0, "/api/alpha/decisions");
    let body: serde_json::Value = serde_json::from_str(&reqs[0].1).unwrap();
    assert_eq!(body["model"], "typesafe/jev-1.13");
    assert_eq!(body["questions"]["category"]["type"], "choice");
    assert_eq!(body["questions"]["relevant"]["type"], "noul");
    assert_eq!(body["questions"]["salesiness"]["type"], "score");
    assert!(body["state"].as_str().unwrap().contains("deals@mail.shop.com"));
    assert_eq!(reqs[1].0, "/api/v1/chat/completions");
}
