//! Header and body parsing helpers on top of `mail-parser`.

use crate::safety::{parse_auth_results, AuthResults};
use crate::unsub::find_body_unsub_link;
use mail_parser::MessageParser;
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedHeader {
    pub from_addr: String,
    pub from_name: Option<String>,
    pub from_domain: String,
    pub subject: String,
    pub date: i64,
    pub message_id: Option<String>,
    pub list_unsub_raw: Option<String>,
    pub list_unsub_post: Option<String>,
    pub auth: AuthResults,
}

/// All values of header `name` (case-insensitive), with folding removed.
pub fn raw_header_values(bytes: &[u8], name: &str) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let head = match text.find("\r\n\r\n").or_else(|| text.find("\n\n")) {
        Some(i) => &text[..i],
        None => &text[..],
    };
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    let prefix = format!("{}:", name.to_ascii_lowercase());
    for line in head.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(c) = current.as_mut() {
                c.push(' ');
                c.push_str(line.trim());
            }
            continue;
        }
        if let Some(c) = current.take() {
            out.push(c);
        }
        if line.len() >= prefix.len() && line[..prefix.len()].eq_ignore_ascii_case(&prefix) {
            current = Some(line[prefix.len()..].trim().to_string());
        }
    }
    if let Some(c) = current {
        out.push(c);
    }
    out
}

pub fn domain_of(addr: &str) -> String {
    addr.rsplit_once('@').map(|(_, d)| d.to_ascii_lowercase()).unwrap_or_default()
}

pub fn parse_header_block(bytes: &[u8]) -> Option<ParsedHeader> {
    let msg = MessageParser::default().parse(bytes)?;
    let from = msg.from().and_then(|a| a.first());
    let from_addr = from.and_then(|a| a.address()).map(|s| s.trim().to_ascii_lowercase())?;
    if from_addr.is_empty() {
        return None;
    }
    let from_name = from
        .and_then(|a| a.name())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some(ParsedHeader {
        from_domain: domain_of(&from_addr),
        from_addr,
        from_name,
        subject: msg.subject().unwrap_or("").trim().to_string(),
        date: msg.date().map(|d| d.to_timestamp()).unwrap_or(0),
        message_id: msg.message_id().map(str::to_string),
        list_unsub_raw: raw_header_values(bytes, "List-Unsubscribe").into_iter().next(),
        list_unsub_post: raw_header_values(bytes, "List-Unsubscribe-Post").into_iter().next(),
        auth: parse_auth_results(&raw_header_values(bytes, "Authentication-Results")),
    })
}

/// Recipients (To + Cc) of a header block, lowercased.
pub fn recipients(bytes: &[u8]) -> Vec<String> {
    let Some(msg) = MessageParser::default().parse(bytes) else { return vec![] };
    let mut out = Vec::new();
    for list in [msg.to(), msg.cc()].into_iter().flatten() {
        for a in list.iter() {
            if let Some(addr) = a.address() {
                out.push(addr.trim().to_ascii_lowercase());
            }
        }
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BodySample {
    pub snippet: String,
    pub body_unsub_url: Option<String>,
}

fn strip_re() -> &'static (Regex, Regex, Regex) {
    static RE: OnceLock<(Regex, Regex, Regex)> = OnceLock::new();
    RE.get_or_init(|| {
        (
            Regex::new(r"(?is)<(style|script|head)\b.*?</(style|script|head)>").unwrap(),
            Regex::new(r"(?s)<[^>]*>").unwrap(),
            Regex::new(r"\s+").unwrap(),
        )
    })
}

pub fn html_to_text(html: &str) -> String {
    let (blocks, tags, ws) = strip_re();
    let t = blocks.replace_all(html, " ");
    let t = tags.replace_all(&t, " ");
    let t = t
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&zwnj;", "")
        .replace("&#8203;", "")
        .replace(['\u{200c}', '\u{034f}'], "");
    ws.replace_all(&t, " ").trim().to_string()
}

pub fn truncate_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n).collect();
        t.push('…');
        t
    }
}

pub const SNIPPET_CHARS: usize = 300;

pub fn parse_body_sample(bytes: &[u8]) -> BodySample {
    let Some(msg) = MessageParser::default().parse(bytes) else { return BodySample::default() };
    let html = msg.body_html(0).map(|c| c.into_owned());
    let text = msg
        .body_text(0)
        .map(|c| c.into_owned())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| html.as_deref().map(html_to_text).unwrap_or_default());
    let (_, _, ws) = strip_re();
    let snippet = truncate_chars(ws.replace_all(&text, " ").trim(), SNIPPET_CHARS);
    BodySample { snippet, body_unsub_url: html.as_deref().and_then(find_body_unsub_link) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDR: &str = "From: \"Shopee MY\" <Info@Mail.Shopee.com.my>\r\n\
Subject: =?UTF-8?B?MTEuMTEgU2FsZSDwn5Sl?=\r\n\
Date: Tue, 11 Nov 2025 08:00:00 +0800\r\n\
Message-ID: <abc@shopee>\r\n\
Authentication-Results: mx.google.com;\r\n       dkim=pass header.i=@mail.shopee.com.my;\r\n       spf=pass smtp.mailfrom=bounce.shopee.com.my\r\n\
List-Unsubscribe: <mailto:u@bounce.shopee.com.my>,\r\n <https://mail.shopee.com.my/u?x=1>\r\n\
List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\n";

    #[test]
    fn parses_marketing_header() {
        let h = parse_header_block(HDR.as_bytes()).unwrap();
        assert_eq!(h.from_addr, "info@mail.shopee.com.my");
        assert_eq!(h.from_domain, "mail.shopee.com.my");
        assert_eq!(h.from_name.as_deref(), Some("Shopee MY"));
        assert_eq!(h.subject, "11.11 Sale 🔥");
        assert!(h.date > 1_700_000_000);
        assert_eq!(
            h.list_unsub_raw.as_deref(),
            Some("<mailto:u@bounce.shopee.com.my>, <https://mail.shopee.com.my/u?x=1>")
        );
        assert_eq!(h.list_unsub_post.as_deref(), Some("List-Unsubscribe=One-Click"));
        assert!(h.auth.authenticated());
    }

    #[test]
    fn body_sample_from_html() {
        let raw = "From: a@b.com\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
<html><head><style>p{}</style></head><body><p>Big   deals &amp; more</p>\
<a href=\"https://b.com/unsub?id=1&amp;t=2\">Unsubscribe</a></body></html>";
        let s = parse_body_sample(raw.as_bytes());
        assert!(s.snippet.starts_with("Big deals & more"), "{}", s.snippet);
        assert_eq!(s.body_unsub_url.as_deref(), Some("https://b.com/unsub?id=1&t=2"));
    }

    #[test]
    fn recipients_lowercased() {
        let raw = "From: me@x.com\r\nTo: A <Alice@Y.com>, bob@z.com\r\nCc: c@w.com\r\n\r\n";
        assert_eq!(recipients(raw.as_bytes()), vec!["alice@y.com", "bob@z.com", "c@w.com"]);
    }
}
