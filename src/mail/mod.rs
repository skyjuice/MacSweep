//! Mail access. Everything the scanner needs goes through [`MailSource`], so Gmail is the
//! first implementation and generic IMAP / Gmail API can be added without touching the core.

pub mod gmail_imap;
pub mod parse;

use anyhow::Result;
use std::collections::HashSet;

/// Header-level data for one message, as fetched (read-only, never marks as read).
#[derive(Debug, Clone)]
pub struct RawMessage {
    pub uid: u32,
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub size: u32,
    pub header: Vec<u8>,
}

/// One INBOX message found for a sender at clean time (server-side, not limited to the scan window).
#[derive(Debug, Clone, PartialEq)]
pub struct InboxMsg {
    pub uid: u32,
    pub message_id: Option<String>,
    pub flagged: bool,
    pub size: u32,
}

/// Mailbox-changing operations (P1). Archive = remove from INBOX, never delete.
pub trait MailActions {
    /// INBOX messages whose From address is exactly `address` (all of them, any age).
    fn inbox_messages_from(&mut self, address: &str) -> Result<Vec<InboxMsg>>;
    /// Archive (Gmail: move INBOX → All Mail, i.e. remove the Inbox label).
    fn archive(&mut self, uids: &[u32]) -> Result<()>;
    /// Put archived messages from `address` back into INBOX by Message-ID. Returns how many.
    fn restore_to_inbox(&mut self, address: &str, message_ids: &HashSet<String>) -> Result<usize>;
}

pub trait MailSource {
    /// Select INBOX read-only; return `(uid_validity, uids)` newest-last, capped to `max` newest.
    fn inbox_uids_since(&mut self, days: u32, max: usize) -> Result<(u32, Vec<u32>)>;
    /// UIDs in the currently selected INBOX that Gmail files under a category tab
    /// (`promotions`, `social`, `updates`, `forums`). Non-Gmail sources return empty.
    fn category_uids(&mut self, category: &str) -> Result<HashSet<u32>>;
    fn fetch_headers(&mut self, uids: &[u32]) -> Result<Vec<RawMessage>>;
    /// Full RFC 822 bytes for a few sample messages (snippet + body unsubscribe link).
    fn fetch_bodies(&mut self, uids: &[u32]) -> Result<Vec<(u32, Vec<u8>)>>;
    /// Lowercased addresses the user has sent mail to (never-touch signal). Called last.
    fn sent_recipients(&mut self, days: u32) -> Result<HashSet<String>>;
}
