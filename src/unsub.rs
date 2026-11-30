//! Unsubscribe-method detection: RFC 8058 one-click, RFC 2369 mailto/http, and body links.
//!
//! Detection only. Actually performing an unsubscribe ships in P1.

use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsubMethod {
    /// `List-Unsubscribe` https URL + `List-Unsubscribe-Post: List-Unsubscribe=One-Click`.
    OneClick,
    /// `List-Unsubscribe: <mailto:...>`
    Mailto,
    /// `List-Unsubscribe` http(s) URL without the one-click POST header (landing page).
    Http,
    /// No header; an "unsubscribe" anchor was found in the HTML body.
    BodyLink,
    /// Nothing found → block rule instead.
    None,
}

impl UnsubMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            UnsubMethod::OneClick => "oneclick",
            UnsubMethod::Mailto => "mailto",
            UnsubMethod::Http => "http",
            UnsubMethod::BodyLink => "body_link",
            UnsubMethod::None => "none",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "oneclick" => UnsubMethod::OneClick,
            "mailto" => UnsubMethod::Mailto,
            "http" => UnsubMethod::Http,
            "body_link" => UnsubMethod::BodyLink,
            _ => UnsubMethod::None,
        }
    }

    /// Human label used in tables and the "why still here" sentence.
    pub fn label(self) -> &'static str {
        match self {
            UnsubMethod::OneClick => "one-click unsubscribe",
            UnsubMethod::Mailto => "unsubscribe by email",
            UnsubMethod::Http => "unsubscribe page (header)",
            UnsubMethod::BodyLink => "unsubscribe link in body",
            UnsubMethod::None => "no unsubscribe option",
        }
    }

    /// Whether this method can be completed without a browser or the user.
    pub fn is_automatic(self) -> bool {
        matches!(self, UnsubMethod::OneClick | UnsubMethod::Mailto)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ListUnsubscribe {
    pub http: Vec<String>,
    pub mailto: Vec<String>,
}

/// Parse an (unfolded) `List-Unsubscribe` header value: `<mailto:a@b?subject=x>, <https://...>`.
pub fn parse_list_unsubscribe(raw: &str) -> ListUnsubscribe {
    let mut out = ListUnsubscribe::default();
    let mut rest = raw;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else { break };
        let entry: String = after[..end].split_whitespace().collect();
        let lower = entry.to_ascii_lowercase();
        if lower.starts_with("mailto:") {
            out.mailto.push(entry);
        } else if lower.starts_with("https://") || lower.starts_with("http://") {
            out.http.push(entry);
        }
        rest = &after[end + 1..];
    }
    out
}

/// RFC 8058: `List-Unsubscribe-Post: List-Unsubscribe=One-Click`.
pub fn is_one_click(post_raw: Option<&str>) -> bool {
    post_raw
        .map(|v| {
            v.split_whitespace()
                .collect::<String>()
                .eq_ignore_ascii_case("List-Unsubscribe=One-Click")
        })
        .unwrap_or(false)
}

/// Pick the best mechanism, cheapest and most reliable first.
pub fn choose_method(
    lu: &ListUnsubscribe,
    one_click: bool,
    body_link: Option<&str>,
) -> (UnsubMethod, Option<String>) {
    let https = lu.http.iter().find(|u| u.to_ascii_lowercase().starts_with("https://"));
    if one_click {
        if let Some(u) = https {
            return (UnsubMethod::OneClick, Some(u.clone()));
        }
    }
    if let Some(m) = lu.mailto.first() {
        return (UnsubMethod::Mailto, Some(m.clone()));
    }
    if let Some(u) = https.or(lu.http.first()) {
        return (UnsubMethod::Http, Some(u.clone()));
    }
    if let Some(u) = body_link {
        return (UnsubMethod::BodyLink, Some(u.to_string()));
    }
    (UnsubMethod::None, None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mailto {
    pub to: String,
    pub subject: String,
    pub body: String,
}

/// Parse `mailto:addr?subject=..&body=..` (RFC 6068). Defaults: subject/body "unsubscribe".
pub fn parse_mailto(target: &str) -> Option<Mailto> {
    let rest = target.strip_prefix("mailto:").or_else(|| target.strip_prefix("MAILTO:"))?;
    let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
    let decode = |s: &str| percent_encoding::percent_decode_str(&s.replace('+', "%20")).decode_utf8_lossy().into_owned();
    let to = decode(addr).trim().to_ascii_lowercase();
    if !to.contains('@') {
        return None;
    }
    let (mut subject, mut body) = (String::new(), String::new());
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k.to_ascii_lowercase().as_str() {
                "subject" => subject = decode(v),
                "body" => body = decode(v),
                _ => {}
            }
        }
    }
    if subject.trim().is_empty() {
        subject = "unsubscribe".into();
    }
    if body.trim().is_empty() {
        body = "unsubscribe".into();
    }
    Some(Mailto { to, subject, body })
}

/// Anchor text / href keywords (EN, MS, ZH; extend as needed).
const KEYWORDS: &[&str] = &[
    "unsubscribe",
    "unsub",
    "opt out",
    "opt-out",
    "optout",
    "manage preferences",
    "email preferences",
    "manage subscription",
    "update your preferences",
    "berhenti langgan",
    "berhenti melanggan",
    "nyahlanggan",
    "nyah langgan",
    "退订",
    "取消订阅",
];

fn anchor_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)<a\b[^>]*?\bhref\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#).unwrap()
    })
}

fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<[^>]*>").unwrap())
}

fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&#38;", "&")
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// Find an unsubscribe link in an HTML body. Anchor-text matches win over href-only matches.
pub fn find_body_unsub_link(html: &str) -> Option<String> {
    let mut href_match: Option<String> = None;
    for cap in anchor_re().captures_iter(html) {
        let href = decode_entities(cap[1].trim());
        let lower_href = href.to_ascii_lowercase();
        if !(lower_href.starts_with("https://") || lower_href.starts_with("http://")) {
            continue;
        }
        let text = decode_entities(&tag_re().replace_all(&cap[2], " ")).to_lowercase();
        if KEYWORDS.iter().any(|k| text.contains(k)) {
            return Some(href);
        }
        if href_match.is_none()
            && ["unsubscribe", "optout", "opt-out", "opt_out"].iter().any(|k| lower_href.contains(k))
        {
            href_match = Some(href);
        }
    }
    href_match
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mailto() {
        let m = parse_mailto("mailto:Unsub-1@Bounce.Shop.com?subject=Remove%20me&body=id%3D42").unwrap();
        assert_eq!(m, Mailto { to: "unsub-1@bounce.shop.com".into(), subject: "Remove me".into(), body: "id=42".into() });
        let d = parse_mailto("mailto:u@x.com").unwrap();
        assert_eq!((d.subject.as_str(), d.body.as_str()), ("unsubscribe", "unsubscribe"));
        assert!(parse_mailto("https://x.com").is_none());
        assert!(parse_mailto("mailto:nobody").is_none());
    }

    #[test]
    fn parses_mixed_header() {
        let lu = parse_list_unsubscribe(
            "<mailto:unsub-123@em.shop.com?subject=unsubscribe>,\r\n <https://em.shop.com/u?id=1&x=2>",
        );
        assert_eq!(lu.mailto, vec!["mailto:unsub-123@em.shop.com?subject=unsubscribe"]);
        assert_eq!(lu.http, vec!["https://em.shop.com/u?id=1&x=2"]);
    }

    #[test]
    fn folded_url_is_rejoined() {
        let lu = parse_list_unsubscribe("<https://a.example.com/very/long\r\n /path?x=1>");
        assert_eq!(lu.http, vec!["https://a.example.com/very/long/path?x=1"]);
    }

    #[test]
    fn one_click_wins_when_post_header_present() {
        let lu = parse_list_unsubscribe("<mailto:u@x.com>, <https://x.com/u>");
        assert!(is_one_click(Some("List-Unsubscribe=One-Click")));
        assert_eq!(
            choose_method(&lu, true, None),
            (UnsubMethod::OneClick, Some("https://x.com/u".into()))
        );
        assert_eq!(choose_method(&lu, false, None).0, UnsubMethod::Mailto);
    }

    #[test]
    fn one_click_needs_https() {
        let lu = parse_list_unsubscribe("<http://x.com/u>");
        assert_eq!(choose_method(&lu, true, None).0, UnsubMethod::Http);
    }

    #[test]
    fn falls_back_to_body_then_none() {
        let lu = ListUnsubscribe::default();
        assert_eq!(choose_method(&lu, false, Some("https://b.com/u")).0, UnsubMethod::BodyLink);
        assert_eq!(choose_method(&lu, false, None), (UnsubMethod::None, None));
    }

    #[test]
    fn finds_body_link_by_text_then_href() {
        let html = r#"<p><a href="https://x.com/shop">Shop</a>
            <a href="https://x.com/track?u=1&amp;p=2"><span>Berhenti Langgan</span></a></p>"#;
        assert_eq!(find_body_unsub_link(html).as_deref(), Some("https://x.com/track?u=1&p=2"));
        let html2 = r#"<a href="https://x.com/optout?id=9">click here</a>"#;
        assert_eq!(find_body_unsub_link(html2).as_deref(), Some("https://x.com/optout?id=9"));
        assert_eq!(find_body_unsub_link(r#"<a href="mailto:x@y">unsubscribe</a>"#), None);
    }
}
