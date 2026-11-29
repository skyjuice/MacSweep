//! Gmail over IMAP with an App Password. Strictly read-only in P0: mailboxes are opened
//! with `EXAMINE` and every fetch uses `BODY.PEEK`, so nothing is marked as read.

use super::{parse::{parse_header_block, recipients}, InboxMsg, MailActions, MailSource, RawMessage};
use crate::config::{GMAIL_IMAP_HOST, GMAIL_IMAP_PORT};
use anyhow::{Context, Result};
use chrono::{Duration, Utc};
use imap::types::{Flag, NameAttribute};
use native_tls::TlsStream;
use std::collections::HashSet;
use std::net::TcpStream;

type Session = imap::Session<TlsStream<TcpStream>>;

const FETCH_CHUNK: usize = 200;
const BODY_CHUNK: usize = 25;

pub struct GmailImap {
    session: Session,
    /// Currently selected mailbox and whether it was opened read-write.
    selected: Option<(String, bool)>,
}

/// IMAP quoted string.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// IMAP `SINCE` date, e.g. `29-Nov-2025`.
pub fn imap_since(days: u32) -> String {
    (Utc::now() - Duration::days(days as i64)).format("%d-%b-%Y").to_string()
}

fn uid_set(uids: &[u32]) -> String {
    uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

impl GmailImap {
    /// Log in. Returns the raw IMAP error text on failure so onboarding can explain it.
    pub fn connect(email: &str, app_password: &str) -> std::result::Result<Self, String> {
        let tls = native_tls::TlsConnector::builder().build().map_err(|e| e.to_string())?;
        let client = imap::connect((GMAIL_IMAP_HOST, GMAIL_IMAP_PORT), GMAIL_IMAP_HOST, &tls)
            .map_err(|e| format!("connect: {e}"))?;
        let session = client.login(email, app_password).map_err(|(e, _)| e.to_string())?;
        Ok(Self { session, selected: None })
    }

    /// Message count in INBOX (used by onboarding to show "connected, N emails").
    pub fn inbox_count(&mut self) -> Result<u32> {
        let n = self.session.examine("INBOX")?.exists;
        self.selected = Some(("INBOX".into(), false));
        Ok(n)
    }

    fn find_sent_mailbox(&mut self) -> Result<Option<String>> {
        let names = self.session.list(None, Some("*"))?;
        for n in names.iter() {
            if n.attributes().iter().any(|a| matches!(a, NameAttribute::Custom(c) if c.eq_ignore_ascii_case("\\Sent"))) {
                return Ok(Some(n.name().to_string()));
            }
        }
        Ok(names.iter().find(|n| n.name() == "[Gmail]/Sent Mail").map(|n| n.name().to_string()))
    }

    fn find_special(&mut self, attr: &str, fallback: &str) -> Result<String> {
        let names = self.session.list(None, Some("*"))?;
        for n in names.iter() {
            if n.attributes().iter().any(|a| matches!(a, NameAttribute::Custom(c) if c.eq_ignore_ascii_case(attr))) {
                return Ok(n.name().to_string());
            }
        }
        Ok(fallback.to_string())
    }

    fn ensure_selected(&mut self, mailbox: &str, writable: bool) -> Result<()> {
        if let Some((m, rw)) = &self.selected {
            if m == mailbox && (*rw || !writable) {
                return Ok(());
            }
        }
        if writable {
            self.session.select(mailbox).with_context(|| format!("SELECT {mailbox}"))?;
        } else {
            self.session.examine(mailbox).with_context(|| format!("EXAMINE {mailbox}"))?;
        }
        self.selected = Some((mailbox.to_string(), writable));
        Ok(())
    }

    /// Messages in the selected mailbox whose From is exactly `address`.
    fn messages_from_in_selected(&mut self, address: &str) -> Result<Vec<InboxMsg>> {
        let mut uids: Vec<u32> = self
            .session
            .uid_search(format!("FROM {}", quoted(address)))
            .context("UID SEARCH FROM")?
            .into_iter()
            .collect();
        uids.sort_unstable();
        let mut out = vec![];
        for chunk in uids.chunks(FETCH_CHUNK) {
            let fetches = self.session.uid_fetch(uid_set(chunk), "(UID FLAGS RFC822.SIZE BODY.PEEK[HEADER])")?;
            for f in fetches.iter() {
                let (Some(uid), Some(h)) = (f.uid, f.header()) else { continue };
                // IMAP FROM is a substring match; verify the exact address.
                let Some(parsed) = parse_header_block(h) else { continue };
                if parsed.from_addr != address {
                    continue;
                }
                out.push(InboxMsg {
                    uid,
                    message_id: parsed.message_id,
                    flagged: f.flags().contains(&Flag::Flagged),
                    size: f.size.unwrap_or(0),
                });
            }
        }
        Ok(out)
    }

    pub fn logout(mut self) {
        let _ = self.session.logout();
    }
}

impl MailActions for GmailImap {
    fn inbox_messages_from(&mut self, address: &str) -> Result<Vec<InboxMsg>> {
        self.ensure_selected("INBOX", true)?;
        self.messages_from_in_selected(address)
    }

    fn archive(&mut self, uids: &[u32]) -> Result<()> {
        if uids.is_empty() {
            return Ok(());
        }
        let all_mail = self.find_special("\\All", "[Gmail]/All Mail")?;
        self.ensure_selected("INBOX", true)?;
        for chunk in uids.chunks(FETCH_CHUNK) {
            // Gmail: moving out of INBOX into All Mail == Archive (removes only the Inbox label).
            self.session
                .uid_mv(uid_set(chunk), &all_mail)
                .with_context(|| format!("UID MOVE → {all_mail}"))?;
        }
        Ok(())
    }

    fn restore_to_inbox(&mut self, address: &str, message_ids: &HashSet<String>) -> Result<usize> {
        let all_mail = self.find_special("\\All", "[Gmail]/All Mail")?;
        self.ensure_selected(&all_mail, true)?;
        let found: Vec<u32> = self
            .messages_from_in_selected(address)?
            .into_iter()
            .filter(|m| m.message_id.as_ref().map(|id| message_ids.contains(id)).unwrap_or(false))
            .map(|m| m.uid)
            .collect();
        for chunk in found.chunks(FETCH_CHUNK) {
            // Gmail: copying into INBOX re-adds the Inbox label (no duplicate is created).
            self.session.uid_copy(uid_set(chunk), "INBOX").context("UID COPY → INBOX")?;
        }
        Ok(found.len())
    }
}

impl MailSource for GmailImap {
    fn inbox_uids_since(&mut self, days: u32, max: usize) -> Result<(u32, Vec<u32>)> {
        let mbox = self.session.examine("INBOX").context("EXAMINE INBOX")?;
        self.selected = Some(("INBOX".into(), false));
        let validity = mbox.uid_validity.unwrap_or(0);
        let mut uids: Vec<u32> = self
            .session
            .uid_search(format!("SINCE {}", imap_since(days)))
            .context("UID SEARCH")?
            .into_iter()
            .collect();
        uids.sort_unstable();
        if uids.len() > max {
            uids = uids.split_off(uids.len() - max);
        }
        Ok((validity, uids))
    }

    fn category_uids(&mut self, category: &str) -> Result<HashSet<u32>> {
        // Gmail extension; ignore failures so a non-Gmail server still scans.
        Ok(self
            .session
            .uid_search(format!("X-GM-RAW \"category:{category}\""))
            .unwrap_or_default())
    }

    fn fetch_headers(&mut self, uids: &[u32]) -> Result<Vec<RawMessage>> {
        let mut out = Vec::with_capacity(uids.len());
        for chunk in uids.chunks(FETCH_CHUNK) {
            let fetches = self
                .session
                .uid_fetch(uid_set(chunk), "(UID FLAGS RFC822.SIZE BODY.PEEK[HEADER])")
                .context("UID FETCH headers")?;
            for f in fetches.iter() {
                let (Some(uid), Some(header)) = (f.uid, f.header()) else { continue };
                let flags = f.flags();
                out.push(RawMessage {
                    uid,
                    seen: flags.contains(&Flag::Seen),
                    flagged: flags.contains(&Flag::Flagged),
                    answered: flags.contains(&Flag::Answered),
                    size: f.size.unwrap_or(0),
                    header: header.to_vec(),
                });
            }
        }
        Ok(out)
    }

    fn fetch_bodies(&mut self, uids: &[u32]) -> Result<Vec<(u32, Vec<u8>)>> {
        let mut out = Vec::with_capacity(uids.len());
        for chunk in uids.chunks(BODY_CHUNK) {
            let fetches = self.session.uid_fetch(uid_set(chunk), "(UID BODY.PEEK[])").context("UID FETCH body")?;
            for f in fetches.iter() {
                if let (Some(uid), Some(body)) = (f.uid, f.body()) {
                    out.push((uid, body.to_vec()));
                }
            }
        }
        Ok(out)
    }

    fn sent_recipients(&mut self, days: u32) -> Result<HashSet<String>> {
        let Some(sent) = self.find_sent_mailbox()? else { return Ok(HashSet::new()) };
        self.ensure_selected(&sent, false)?;
        let uids: Vec<u32> = self.session.uid_search(format!("SINCE {}", imap_since(days)))?.into_iter().collect();
        let mut out = HashSet::new();
        for chunk in uids.chunks(FETCH_CHUNK) {
            let fetches = self.session.uid_fetch(uid_set(chunk), "(UID BODY.PEEK[HEADER])")?;
            for f in fetches.iter() {
                if let Some(h) = f.header() {
                    out.extend(recipients(h));
                }
            }
        }
        Ok(out)
    }
}
