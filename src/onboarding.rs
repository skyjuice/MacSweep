//! Onboarding steps, copy and validators, shared by the CLI wizard and the future GUI.
//!
//! Principle: MacSweep never sees the user's Google password. It uses a Gmail **App Password**
//! (16 letters, MacSweep-only, revocable at any time) stored in the macOS Keychain.

use crate::ai::openrouter::{self, KeyInfo};
use crate::mail::gmail_imap::GmailImap;

pub const TWO_STEP_URL: &str = "https://myaccount.google.com/signinoptions/twosv";
pub const APP_PASSWORDS_URL: &str = "https://myaccount.google.com/apppasswords";
pub const APP_PASSWORD_HELP_URL: &str = "https://support.google.com/accounts/answer/185833";
pub const OPENROUTER_HOME_URL: &str = "https://openrouter.ai";
pub const OPENROUTER_KEYS_URL: &str = "https://openrouter.ai/keys";
pub const OPENROUTER_CREDITS_URL: &str = "https://openrouter.ai/settings/credits";
pub const OPENROUTER_FAQ_URL: &str = "https://openrouter.ai/docs/faq";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Welcome,
    TwoStep,
    AppPassword,
    TestConnection,
    OpenRouterKey,
    Models,
    Done,
}

pub struct StepCopy {
    pub step: Step,
    pub title: &'static str,
    pub body: &'static str,
    pub link: Option<(&'static str, &'static str)>,
}

pub const STEPS: &[StepCopy] = &[
    StepCopy {
        step: Step::Welcome,
        title: "Welcome to MacSweep",
        body: "MacSweep scans your Gmail inbox read-only, finds senders you no longer need, and tells you \
whether each one can be unsubscribed. Nothing is clicked, sent or moved until you press Clean.\n\
What leaves your Mac: sender, subject lines and a 300-character preview go to OpenRouter (Jev + a small \
analyst model) for classification. Full emails and attachments never leave your Mac. Everything else \
is stored locally in SQLite; passwords and keys live in the macOS Keychain.",
        link: None,
    },
    StepCopy {
        step: Step::TwoStep,
        title: "Turn on 2-Step Verification",
        body: "Google only lets you create an App Password when 2-Step Verification is on. \
If it's already on, continue.",
        link: Some(("Open 2-Step Verification", TWO_STEP_URL)),
    },
    StepCopy {
        step: Step::AppPassword,
        title: "Create an App Password for MacSweep",
        body: "Open App Passwords, type \"MacSweep\" as the app name and press Create. Google shows a \
16-letter code. Paste it here. This is NOT your Google password: it only works for mail access, only \
MacSweep has it, and you can revoke it on the same page at any time.",
        link: Some(("Open App Passwords", APP_PASSWORDS_URL)),
    },
    StepCopy {
        step: Step::TestConnection,
        title: "Test the connection",
        body: "MacSweep signs in to imap.gmail.com read-only and counts your inbox. Nothing is changed.",
        link: None,
    },
    StepCopy {
        step: Step::OpenRouterKey,
        title: "Connect OpenRouter (AI)",
        body: "MacSweep's AI runs through OpenRouter: one account and one API key give access to Jev and \
the analyst model. If you don't have an account yet, MacSweep walks you through creating one \
(about 3 minutes). The key is checked with a free call and stored in the macOS Keychain.",
        link: None,
    },
    StepCopy {
        step: Step::Models,
        title: "AI models",
        body: "Jev makes the typed decisions for every sender. A cheap analyst model is only called when \
Jev is unsure. Both are tested with a tiny request.",
        link: None,
    },
    StepCopy {
        step: Step::Done,
        title: "You're set",
        body: "Run a scan to see which senders are cluttering your inbox and how each can be unsubscribed.",
        link: None,
    },
];

/// Sub-guide shown inside `Step::OpenRouterKey` for users without an OpenRouter account/key.
/// Facts from openrouter.ai/docs/faq and /docs/api-reference/authentication (checked 2026-11).
pub const OPENROUTER_GUIDE: &[StepCopy] = &[
    StepCopy {
        step: Step::OpenRouterKey,
        title: "1 · Create an OpenRouter account",
        body: "Open openrouter.ai and press Sign up (top-right). Use whichever sign-in you prefer. \
OpenRouter is a single account for hundreds of AI models; MacSweep only uses two of them.",
        link: Some(("Open openrouter.ai", OPENROUTER_HOME_URL)),
    },
    StepCopy {
        step: Step::OpenRouterKey,
        title: "2 · Add a little credit",
        body: "Jev is pay-per-use and very cheap: classifying ~600 senders costs about $0.02, and analyst \
escalations add a few cents. $5 lasts a long time. OpenRouter adds a 5.5% fee on purchases ($0.80 \
minimum) and accepts cards, AliPay and USDC. New accounts get a small free allowance, which may not \
cover paid models. Unused credit may expire after a year, so don't over-buy.",
        link: Some(("Open Credits", OPENROUTER_CREDITS_URL)),
    },
    StepCopy {
        step: Step::OpenRouterKey,
        title: "3 · Create a key just for MacSweep",
        body: "On the Keys page press Create Key. Name it \"MacSweep\" and set a credit limit (e.g. $2 \
per month). OpenRouter recommends a limit on every key, and it caps what MacSweep can ever spend. \
Press Create, then copy the key right away. It starts with sk-or-v1-. Treat it like a password.",
        link: Some(("Open Keys", OPENROUTER_KEYS_URL)),
    },
];

pub fn copy(step: Step) -> &'static StepCopy {
    STEPS.iter().find(|c| c.step == step).expect("copy for every step")
}

/// Accept Gmail and Google Workspace addresses; normalize case and whitespace.
pub fn validate_email(input: &str) -> Result<String, String> {
    let e = input.trim().to_ascii_lowercase();
    let Some((local, domain)) = e.split_once('@') else {
        return Err("That doesn't look like an email address.".into());
    };
    if local.is_empty() || !domain.contains('.') || e.contains(' ') {
        return Err("That doesn't look like an email address.".into());
    }
    Ok(e)
}

/// Google shows app passwords as `abcd efgh ijkl mnop`; accept any spacing.
pub fn normalize_app_password(input: &str) -> Result<String, String> {
    let p: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if p.len() == 16 && p.chars().all(|c| c.is_ascii_alphabetic()) {
        Ok(p.to_ascii_lowercase())
    } else if p.len() > 16 || p.chars().any(|c| !c.is_ascii_alphabetic()) {
        Err("App Passwords are exactly 16 letters (no digits or symbols). If you pasted your normal \
Google password, create an App Password instead."
            .into())
    } else {
        Err(format!("Expected 16 letters, got {}. Copy the whole code Google shows.", p.len()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImapProblem {
    WrongAppPassword,
    NeedsAppPassword,
    WebLoginRequired,
    ImapDisabled,
    Network,
    Unknown,
}

/// Map Gmail IMAP error text to a plain-language fix.
pub fn explain_imap_error(raw: &str) -> (ImapProblem, String) {
    let l = raw.to_ascii_lowercase();
    let (p, msg) = if l.contains("application-specific password required") {
        (ImapProblem::NeedsAppPassword, "Google wants an App Password, not your normal password. Create one at the App Passwords page and paste the 16 letters.")
    } else if l.contains("authenticationfailed") || l.contains("invalid credentials") {
        (ImapProblem::WrongAppPassword, "Gmail rejected the code. Check the email address, or create a fresh App Password (old ones stop working if you change your Google password).")
    } else if l.contains("web login required") || l.contains("log in via your web browser") || l.contains("webalert") {
        (ImapProblem::WebLoginRequired, "Google wants you to confirm this sign-in. Open gmail.com in your browser, approve any security prompt, then try again.")
    } else if l.contains("imap access is disabled") || l.contains("not enabled for imap") {
        (ImapProblem::ImapDisabled, "IMAP is disabled for this account. For Google Workspace accounts your admin must allow IMAP / App Passwords.")
    } else if l.contains("connect:") || l.contains("timed out") || l.contains("dns") || l.contains("network") {
        (ImapProblem::Network, "Couldn't reach imap.gmail.com. Check your internet connection or VPN/firewall.")
    } else {
        (ImapProblem::Unknown, "Gmail refused the sign-in.")
    };
    (p, format!("{msg}\n  (server said: {})", raw.trim()))
}

#[derive(Debug, Clone)]
pub struct GmailCheck {
    pub inbox_count: u32,
}

/// Step 4: log in read-only and count the inbox.
pub fn test_gmail(email: &str, app_password: &str) -> Result<GmailCheck, (ImapProblem, String)> {
    let mut g = GmailImap::connect(email, app_password).map_err(|e| explain_imap_error(&e))?;
    let n = g.inbox_count().map_err(|e| explain_imap_error(&format!("{e:#}")))?;
    g.logout();
    Ok(GmailCheck { inbox_count: n })
}

/// Cheap local format check before any network call.
pub fn check_openrouter_key_format(key: &str) -> Result<String, String> {
    let k: String = key.chars().filter(|c| !c.is_whitespace()).collect();
    if k.is_empty() {
        return Err("Nothing pasted.".into());
    }
    if !k.starts_with("sk-or-") {
        return Err(format!(
            "OpenRouter keys start with \"sk-or-v1-\". Create one at {OPENROUTER_KEYS_URL} (not a key from another AI provider)."
        ));
    }
    if k.len() < 20 {
        return Err("That key looks cut off. Copy the whole key.".into());
    }
    Ok(k)
}

/// Step 5: validate the OpenRouter key (free call).
pub fn test_openrouter(key: &str) -> anyhow::Result<KeyInfo> {
    let k = check_openrouter_key_format(key).map_err(anyhow::Error::msg)?;
    openrouter::verify_key(&k)
}

/// Warnings worth showing after a key verifies (spend limit nearly used, no credit yet).
pub fn key_warnings(info: &KeyInfo) -> Vec<String> {
    let mut w = vec![];
    if info.is_free_tier == Some(true) {
        w.push(format!(
            "No credit purchased on this account yet. Jev calls may fail with \"402 out of credit\". Add credit at {OPENROUTER_CREDITS_URL}"
        ));
    }
    if let Some(r) = info.limit_remaining {
        if r < 0.05 {
            w.push(format!("This key has only ${r:.2} of its limit left. Raise it at {OPENROUTER_KEYS_URL}"));
        }
    }
    if info.limit.is_none() {
        w.push("This key has no spend limit. Consider setting one (e.g. $2/month) on the Keys page.".into());
    }
    w
}

/// `sk-or-v1-…a1b2`: safe to display.
pub fn mask_key(key: &str) -> String {
    let k = key.trim();
    if k.len() <= 12 {
        return "••••".into();
    }
    format!("{}…{}", &k[..9], &k[k.len() - 4..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_password_normalization() {
        assert_eq!(normalize_app_password("abcd efgh ijkl mnop").unwrap(), "abcdefghijklmnop");
        assert_eq!(normalize_app_password(" ABCDEFGHIJKLMNOP\n").unwrap(), "abcdefghijklmnop");
        assert!(normalize_app_password("abcd efgh").unwrap_err().contains("got 8"));
        assert!(normalize_app_password("MyGooglePassw0rd!").unwrap_err().contains("16 letters"));
    }

    #[test]
    fn email_validation() {
        assert_eq!(validate_email("  Me@Gmail.com ").unwrap(), "me@gmail.com");
        assert!(validate_email("nope").is_err());
        assert!(validate_email("a@b").is_err());
    }

    #[test]
    fn imap_error_mapping() {
        let cases = [
            ("No Response: [ALERT] Application-specific password required: https://support.google.com/accounts/answer/185833 (Failure)", ImapProblem::NeedsAppPassword),
            ("No Response: [AUTHENTICATIONFAILED] Invalid credentials (Failure)", ImapProblem::WrongAppPassword),
            ("No Response: [ALERT] Please log in via your web browser", ImapProblem::WebLoginRequired),
            ("No Response: [ALERT] IMAP access is disabled for your domain", ImapProblem::ImapDisabled),
            ("connect: failed to lookup address information", ImapProblem::Network),
            ("something odd", ImapProblem::Unknown),
        ];
        for (raw, want) in cases {
            assert_eq!(explain_imap_error(raw).0, want, "{raw}");
        }
    }

    #[test]
    fn openrouter_key_checks() {
        assert!(check_openrouter_key_format("").is_err());
        assert!(check_openrouter_key_format("sk-ant-api03-xxxxxxxxxxxxxxxx").unwrap_err().contains("sk-or-v1-"));
        assert!(check_openrouter_key_format("sk-or-v1-abc").unwrap_err().contains("cut off"));
        let k = format!("sk-or-v1-{}", "a".repeat(64));
        assert_eq!(check_openrouter_key_format(&format!(" {k}\n")).unwrap(), k);
        assert_eq!(mask_key(&format!("sk-or-v1-{}b1c2", "0".repeat(60))), "sk-or-v1-…b1c2");

        let free = KeyInfo { label: None, usage: Some(0.0), limit: None, limit_remaining: None, is_free_tier: Some(true) };
        let w = key_warnings(&free);
        assert!(w.iter().any(|m| m.contains("No credit")) && w.iter().any(|m| m.contains("no spend limit")));
        let ok = KeyInfo { label: None, usage: Some(0.1), limit: Some(2.0), limit_remaining: Some(1.9), is_free_tier: Some(false) };
        assert!(key_warnings(&ok).is_empty());
    }

    #[test]
    fn every_step_has_copy() {
        for s in [Step::Welcome, Step::TwoStep, Step::AppPassword, Step::TestConnection, Step::OpenRouterKey, Step::Models, Step::Done] {
            assert!(!copy(s).title.is_empty());
        }
    }
}
