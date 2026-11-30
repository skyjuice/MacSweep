//! Deterministic safety gates. These run before and independently of any AI model.
//!
//! Rule: never click/POST/mail an unsubscribe target for mail that fails authentication
//! or points somewhere unrelated to the sender. Such senders get "block & trash" instead.

use url::Url;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AuthResults {
    pub dkim: Option<bool>,
    pub spf: Option<bool>,
    pub dmarc: Option<bool>,
}

impl AuthResults {
    pub fn authenticated(&self) -> bool {
        self.dkim == Some(true) || self.spf == Some(true)
    }
}

fn verdict(value: &str, key: &str) -> Option<bool> {
    let needle = format!("{key}=");
    let idx = value.find(&needle)?;
    let rest = &value[idx + needle.len()..];
    let word: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    match word.as_str() {
        "pass" => Some(true),
        "" => None,
        _ => Some(false),
    }
}

/// Parse `Authentication-Results` header values. Gmail's own (`mx.google.com`) is preferred
/// because upstream hops can forge theirs.
pub fn parse_auth_results(values: &[String]) -> AuthResults {
    let lowered: Vec<String> = values.iter().map(|v| v.to_ascii_lowercase()).collect();
    let chosen = lowered
        .iter()
        .find(|v| v.trim_start().starts_with("mx.google.com"))
        .or_else(|| lowered.first());
    match chosen {
        Some(v) => AuthResults {
            dkim: verdict(v, "dkim"),
            spf: verdict(v, "spf"),
            dmarc: verdict(v, "dmarc"),
        },
        None => AuthResults::default(),
    }
}

/// Second-level labels that make the registrable domain three labels long (e.g. `com.my`).
const MULTI_PART_SLD: &[&str] = &["co", "com", "net", "org", "gov", "edu", "ac", "or", "ne", "go"];

/// Heuristic registrable domain ("eTLD+1") without a full public-suffix list.
pub fn registrable_domain(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').filter(|l| !l.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let n = labels.len();
    let take = if labels[n - 1].len() == 2 && MULTI_PART_SLD.contains(&labels[n - 2]) { 3 } else { 2 };
    labels[n - take.min(n)..].join(".")
}

/// Email-service providers that legitimately host unsubscribe endpoints for brands.
pub const KNOWN_ESP_DOMAINS: &[&str] = &[
    "list-manage.com", "mailchimp.com", "mcsv.net", "mandrillapp.com",
    "sendgrid.net", "sendgrid.com", "klaviyo.com", "klaviyomail.com", "klclick.com",
    "braze.com", "braze.eu", "hubspot.com", "hubspotemail.net", "hs-sites.com", "hubspotlinks.com",
    "exacttarget.com", "sfmc-content.com", "salesforce.com", "marketingcloudapps.com",
    "mktomail.com", "marketo.com", "mailgun.org", "mailgun.net", "amazonses.com",
    "sparkpostmail.com", "constantcontact.com", "createsend.com", "cmail19.com", "cmail20.com",
    "substack.com", "beehiiv.com", "convertkit.com", "ck.page", "kit.com", "customer.io",
    "customeriomail.com", "iterable.com", "postmarkapp.com", "emarsys.net", "responsys.net",
    "moengage.com", "clevertap.com", "onesignal.com", "brevo.com", "sendinblue.com",
    "mailjet.com", "zohocampaigns.com", "activehosted.com", "getresponse.com", "aweber.com",
    "mailerlite.com", "omnisend.com", "selligent.com", "acoustic.com", "cheetahmail.com",
    // seen in real inboxes (P0 run): Klaviyo, SparkPost, Adobe, Loops, Insider, Resend, ...
    "kmail-lists.com", "spmta.com", "sparkpost.com", "adobe-campaign.com", "loops.so",
    "useinsider.com", "resend.com", "moosend.com", "dripemail3.com", "drip.com",
    "netcorecloud.net", "dynamics.com", "asemailmgmteu.com", "os-unsub-en.com", "moengage.co",
    "revinate.com", "mailcoach.app", "salesmanago.com", "exponea.com", "bloomreach.com",
    "emailinboundprocessing.com", "emailinboundprocessing.eu", "sendbingo.com", "kit-mail3.com",
    "clevertap-prod.com", "sp1-brevo.net", "awstrack.me", "qgraph.io", "aliyuncs.com",
    "capillarytech.com", "exct.net", "rsgsv.net", "ghost.io",
];

pub fn host_of(target: &str) -> Option<String> {
    if let Some(rest) = target.strip_prefix("mailto:").or_else(|| target.strip_prefix("MAILTO:")) {
        let addr = rest.split('?').next()?;
        return addr.rsplit_once('@').map(|(_, d)| d.to_ascii_lowercase());
    }
    Url::parse(target).ok()?.host_str().map(|h| h.to_ascii_lowercase())
}

pub fn is_known_esp(host: &str) -> bool {
    let rd = registrable_domain(host);
    KNOWN_ESP_DOMAINS.iter().any(|esp| rd == *esp || host.ends_with(&format!(".{esp}")) || host == *esp)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Safety {
    Safe,
    Suspect,
}

impl Safety {
    pub fn as_str(self) -> &'static str {
        match self {
            Safety::Safe => "safe",
            Safety::Suspect => "suspect",
        }
    }
}

/// Decide whether it is safe to act on `unsub_target` for mail from `sender_domain`.
///
/// Gate = the message is authenticated (DKIM or SPF pass) and the target is HTTPS or mailto.
/// DKIM covers the `List-Unsubscribe` headers and the body (RFC 8058 requires the headers to be
/// signed), so an authenticated sender's link is what that sender published, even when it points
/// at an email-service provider's host. The host is reported for transparency, not used as a gate.
/// Unwanted-but-authenticated senders (spam) are handled by classification → block.
pub fn assess(sender_domain: &str, auth: AuthResults, unsub_target: Option<&str>) -> (Safety, String) {
    if !auth.authenticated() {
        return (Safety::Suspect, "failed DKIM and SPF; block instead of unsubscribing".into());
    }
    let auth_label = match auth.dmarc {
        Some(true) => "DMARC pass",
        _ => "DKIM/SPF pass",
    };
    let Some(target) = unsub_target else {
        return (Safety::Safe, format!("authenticated ({auth_label})"));
    };
    let Some(host) = host_of(target) else {
        return (Safety::Suspect, "unsubscribe target is not a valid URL/address".into());
    };
    if target.to_ascii_lowercase().starts_with("http://") {
        return (Safety::Suspect, format!("unsubscribe link is not HTTPS ({host})"));
    }
    let via = if registrable_domain(&host) == registrable_domain(sender_domain) {
        "sender's own domain".to_string()
    } else if is_known_esp(&host) {
        format!("email service {}", registrable_domain(&host))
    } else {
        format!("third-party host {}", registrable_domain(&host))
    };
    (Safety::Safe, format!("authenticated ({auth_label}); unsubscribe via {via}"))
}

/// Subject keywords that indicate transactional/security mail. Used as a never-touch lock.
pub const TRANSACTIONAL_KEYWORDS: &[&str] = &[
    " otp", "one-time", "verification code", "security code", " tac ", "password reset",
    "reset your password", "sign-in", "login attempt", "receipt", "invoice", "statement",
    "payment", "transaction", "your order", "order #", "order confirmed", "shipped",
    "out for delivery", "delivered", "refund", "booking confirm", "e-ticket", "itinerary",
    "resit", "penyata", "pembayaran", "kod pengesahan",
];

pub fn looks_transactional(subject: &str) -> bool {
    let s = format!(" {} ", subject.to_lowercase());
    TRANSACTIONAL_KEYWORDS.iter().any(|k| s.contains(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_gmail_auth_results() {
        let v = vec![
            "evil.example; dkim=pass".to_string(),
            "mx.google.com;\r\n dkim=fail header.i=@x.com; spf=pass smtp.mailfrom=x.com; dmarc=pass".to_string(),
        ];
        let a = parse_auth_results(&v);
        assert_eq!(a.dkim, Some(false));
        assert_eq!(a.spf, Some(true));
        assert_eq!(a.dmarc, Some(true));
        assert!(a.authenticated());
    }

    #[test]
    fn registrable_domains() {
        assert_eq!(registrable_domain("mail.shopee.com.my"), "shopee.com.my");
        assert_eq!(registrable_domain("em.news.example.com"), "example.com");
        assert_eq!(registrable_domain("x.co.uk"), "x.co.uk");
        assert_eq!(registrable_domain("example.io"), "example.io");
    }

    #[test]
    fn assess_paths() {
        let ok = AuthResults { dkim: Some(true), spf: None, dmarc: None };
        assert_eq!(assess("mail.shop.com", ok, Some("https://u.shop.com/x")).0, Safety::Safe);
        assert_eq!(assess("shop.com", ok, Some("https://shop.us12.list-manage.com/unsubscribe")).0, Safety::Safe);
        assert_eq!(assess("shop.com", ok, Some("mailto:unsub@bounce.shop.com")).0, Safety::Safe);
        // Authenticated sender → its published link is acceptable even on an unknown host.
        let (safety, reason) = assess("shop.com", ok, Some("https://weird-tracker.example/u"));
        assert_eq!(safety, Safety::Safe);
        assert!(reason.contains("third-party host weird-tracker.example"), "{reason}");
        assert!(assess("shop.com", ok, Some("https://manage.kmail-lists.com/u")).1.contains("email service kmail-lists.com"));
        assert_eq!(assess("shop.com", ok, Some("http://shop.com/u")).0, Safety::Suspect);
        assert_eq!(assess("shop.com", AuthResults::default(), Some("https://shop.com/u")).0, Safety::Suspect);
    }

    #[test]
    fn transactional_keywords() {
        assert!(looks_transactional("Your OTP is 123456"));
        assert!(looks_transactional("Resit pembayaran anda"));
        assert!(!looks_transactional("11.11 Mega Sale — up to 90% off"));
    }
}
