//! Local SQLite store (`~/Library/Application Support/MacSweep/macsweep.sqlite`).
//! Holds mail metadata and decisions only, never secrets.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::path::Path;

const SCHEMA_VERSION: i64 = 2;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS accounts (
  id INTEGER PRIMARY KEY, provider TEXT NOT NULL, email TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS messages (
  id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES accounts(id),
  folder TEXT NOT NULL, uid_validity INTEGER NOT NULL, uid INTEGER NOT NULL,
  message_id TEXT, from_addr TEXT NOT NULL, from_name TEXT, from_domain TEXT NOT NULL,
  subject TEXT NOT NULL, date INTEGER NOT NULL, size_bytes INTEGER NOT NULL,
  is_seen INTEGER NOT NULL, is_flagged INTEGER NOT NULL, is_answered INTEGER NOT NULL,
  gmail_category TEXT, list_unsub_raw TEXT, list_unsub_post TEXT,
  auth_dkim INTEGER, auth_spf INTEGER, auth_dmarc INTEGER, scanned_at INTEGER NOT NULL,
  UNIQUE(account_id, folder, uid_validity, uid));
CREATE INDEX IF NOT EXISTS idx_messages_from ON messages(account_id, from_addr, date);
CREATE TABLE IF NOT EXISTS sent_recipients (
  account_id INTEGER NOT NULL, address TEXT NOT NULL, PRIMARY KEY(account_id, address));
CREATE TABLE IF NOT EXISTS senders (
  id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES accounts(id),
  address TEXT NOT NULL, domain TEXT NOT NULL, display_name TEXT,
  msg_count INTEGER NOT NULL, unread_count INTEGER NOT NULL, read_rate REAL NOT NULL,
  total_bytes INTEGER NOT NULL, first_seen INTEGER NOT NULL, last_seen INTEGER NOT NULL,
  last_opened INTEGER, replied_count INTEGER NOT NULL, flagged_count INTEGER NOT NULL,
  you_wrote_to INTEGER NOT NULL, transactional_ratio REAL NOT NULL, gmail_category TEXT,
  unsub_method TEXT NOT NULL, unsub_target TEXT, safety TEXT NOT NULL, safety_reason TEXT NOT NULL,
  never_touch INTEGER NOT NULL, never_touch_reason TEXT,
  sample_snippet TEXT, body_unsub_url TEXT,
  -- AI verdict (never overwritten by a rescan)
  category TEXT, category_prob REAL, relevant REAL, salesiness REAL, decided_by TEXT,
  analyst_reason TEXT, jev_raw_json TEXT, why_still_here TEXT, recommendation TEXT,
  auto_eligible INTEGER, model_used TEXT, ai_cost REAL, classified_at INTEGER,
  status TEXT NOT NULL DEFAULT 'active',
  UNIQUE(account_id, address));
CREATE TABLE IF NOT EXISTS scans (
  id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL, started_at INTEGER NOT NULL,
  finished_at INTEGER, messages_seen INTEGER, senders_total INTEGER, error TEXT);
-- Reserved for P1/P2 (created now so the schema is stable).
CREATE TABLE IF NOT EXISTS unsub_attempts (
  id INTEGER PRIMARY KEY, sender_id INTEGER NOT NULL, method TEXT NOT NULL, target TEXT,
  http_status INTEGER, outcome TEXT NOT NULL, final_page_text TEXT, screenshot_path TEXT,
  llm_trace_json TEXT, attempted_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS actions (
  id INTEGER PRIMARY KEY, kind TEXT NOT NULL, sender_id INTEGER, message_count INTEGER,
  bytes INTEGER, undo_payload_json TEXT, created_at INTEGER NOT NULL, undone_at INTEGER);
CREATE TABLE IF NOT EXISTS runs (
  id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL, kind TEXT NOT NULL, dry_run INTEGER NOT NULL,
  started_at INTEGER NOT NULL, finished_at INTEGER, summary TEXT);
CREATE TABLE IF NOT EXISTS rules (
  id INTEGER PRIMARY KEY, match_kind TEXT NOT NULL, pattern TEXT NOT NULL, action TEXT NOT NULL,
  source TEXT NOT NULL, created_at INTEGER NOT NULL);
"#;

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MessageRow {
    pub folder: String,
    pub uid_validity: u32,
    pub uid: u32,
    pub message_id: Option<String>,
    pub from_addr: String,
    pub from_name: Option<String>,
    pub from_domain: String,
    pub subject: String,
    pub date: i64,
    pub size_bytes: u32,
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub gmail_category: Option<String>,
    pub list_unsub_raw: Option<String>,
    pub list_unsub_post: Option<String>,
    pub auth_dkim: Option<bool>,
    pub auth_spf: Option<bool>,
    pub auth_dmarc: Option<bool>,
}

/// Deterministic per-sender aggregate produced by a scan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SenderStats {
    pub address: String,
    pub domain: String,
    pub display_name: Option<String>,
    pub msg_count: u32,
    pub unread_count: u32,
    pub read_rate: f64,
    pub total_bytes: u64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub last_opened: Option<i64>,
    pub replied_count: u32,
    pub flagged_count: u32,
    pub you_wrote_to: bool,
    pub transactional_ratio: f64,
    pub gmail_category: Option<String>,
    pub unsub_method: String,
    pub unsub_target: Option<String>,
    pub safety: String,
    pub safety_reason: String,
    pub never_touch: bool,
    pub never_touch_reason: Option<String>,
    pub sample_snippet: Option<String>,
    pub body_unsub_url: Option<String>,
}

/// AI verdict persisted for a sender.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VerdictRow {
    pub category: Option<String>,
    pub category_prob: Option<f64>,
    pub relevant: Option<f64>,
    pub salesiness: Option<f64>,
    pub decided_by: String,
    pub analyst_reason: Option<String>,
    pub jev_raw_json: Option<String>,
    pub why_still_here: String,
    pub recommendation: String,
    pub auto_eligible: bool,
    pub model_used: String,
    pub ai_cost: f64,
    /// Locks from the AI side (e.g. transactional) are OR-ed into `never_touch`.
    pub lock_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sender {
    pub id: i64,
    pub stats: SenderStats,
    pub verdict: Option<VerdictRow>,
    pub status: String,
    /// Explicit user choice (`unsubscribe` | `block` | `keep`); wins over the AI and locks.
    pub user_decision: Option<String>,
    pub acted_at: Option<i64>,
}

impl Sender {
    /// Effective decision: user override, else AI recommendation, else `unclassified`.
    pub fn decision(&self) -> &str {
        self.user_decision
            .as_deref()
            .or(self.verdict.as_ref().map(|v| v.recommendation.as_str()))
            .unwrap_or("unclassified")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActionRow {
    pub id: i64,
    pub run_id: Option<i64>,
    pub kind: String,
    pub sender_id: Option<i64>,
    pub address: Option<String>,
    pub message_count: i64,
    pub bytes: i64,
    pub payload: String,
    pub created_at: i64,
    pub undone_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttemptRow {
    pub run_id: Option<i64>,
    pub address: Option<String>,
    pub method: String,
    pub target: Option<String>,
    pub http_status: Option<i64>,
    pub outcome: String,
    pub detail: Option<String>,
    pub attempted_at: i64,
}

pub struct Store {
    conn: Connection,
}

fn b(v: Option<bool>) -> Option<i64> {
    v.map(|x| x as i64)
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        // v2 (P1 clean): additive columns, safe to re-run.
        for (table, col, ty) in [
            ("senders", "user_decision", "TEXT"),
            ("senders", "acted_at", "INTEGER"),
            ("actions", "run_id", "INTEGER"),
            ("actions", "account_id", "INTEGER"),
            ("actions", "address", "TEXT"),
            ("unsub_attempts", "run_id", "INTEGER"),
            ("unsub_attempts", "account_id", "INTEGER"),
            ("unsub_attempts", "address", "TEXT"),
        ] {
            Self::add_column_if_missing(&conn, table, col, ty)?;
        }
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(Self { conn })
    }

    fn add_column_if_missing(conn: &Connection, table: &str, col: &str, ty: &str) -> Result<()> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let exists = stmt.query_map([], |r| r.get::<_, String>(1))?.filter_map(|r| r.ok()).any(|c| c == col);
        if !exists {
            conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {ty}"), [])?;
        }
        Ok(())
    }

    // ---- settings -------------------------------------------------------------------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn setting_or(&self, key: &str, default: &str) -> Result<String> {
        Ok(self.get_setting(key)?.unwrap_or_else(|| default.to_string()))
    }

    // ---- accounts -------------------------------------------------------------------

    pub fn ensure_account(&self, provider: &str, email: &str) -> Result<i64> {
        self.conn.execute(
            "INSERT OR IGNORE INTO accounts(provider,email,created_at) VALUES(?1,?2,?3)",
            params![provider, email, now()],
        )?;
        Ok(self.conn.query_row("SELECT id FROM accounts WHERE email=?1", [email], |r| r.get(0))?)
    }

    // ---- scans ----------------------------------------------------------------------

    pub fn start_scan(&self, account_id: i64) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO scans(account_id,started_at) VALUES(?1,?2)",
            params![account_id, now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn finish_scan(&self, scan_id: i64, messages: usize, senders: usize, error: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE scans SET finished_at=?2, messages_seen=?3, senders_total=?4, error=?5 WHERE id=?1",
            params![scan_id, now(), messages as i64, senders as i64, error],
        )?;
        Ok(())
    }

    pub fn last_scan_at(&self, account_id: i64) -> Result<Option<i64>> {
        Ok(self.conn.query_row(
            "SELECT MAX(finished_at) FROM scans WHERE account_id=?1 AND error IS NULL",
            [account_id],
            |r| r.get(0),
        )?)
    }

    // ---- messages -------------------------------------------------------------------

    pub fn upsert_messages(&mut self, account_id: i64, rows: &[MessageRow]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO messages(account_id,folder,uid_validity,uid,message_id,from_addr,from_name,
                   from_domain,subject,date,size_bytes,is_seen,is_flagged,is_answered,gmail_category,
                   list_unsub_raw,list_unsub_post,auth_dkim,auth_spf,auth_dmarc,scanned_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)
                 ON CONFLICT(account_id,folder,uid_validity,uid) DO UPDATE SET
                   is_seen=excluded.is_seen, is_flagged=excluded.is_flagged,
                   is_answered=excluded.is_answered, gmail_category=excluded.gmail_category,
                   scanned_at=excluded.scanned_at",
            )?;
            let ts = now();
            for m in rows {
                stmt.execute(params![
                    account_id, m.folder, m.uid_validity, m.uid, m.message_id, m.from_addr, m.from_name,
                    m.from_domain, m.subject, m.date, m.size_bytes, m.seen, m.flagged, m.answered,
                    m.gmail_category, m.list_unsub_raw, m.list_unsub_post, b(m.auth_dkim),
                    b(m.auth_spf), b(m.auth_dmarc), ts
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Drop INBOX rows not seen in this scan (moved/deleted elsewhere) so stats stay honest.
    pub fn prune_messages_not_in(&mut self, account_id: i64, folder: &str, uid_validity: u32, keep: &[u32]) -> Result<usize> {
        let tx = self.conn.transaction()?;
        tx.execute("CREATE TEMP TABLE IF NOT EXISTS keep_uids(uid INTEGER PRIMARY KEY)", [])?;
        tx.execute("DELETE FROM keep_uids", [])?;
        {
            let mut ins = tx.prepare("INSERT OR IGNORE INTO keep_uids(uid) VALUES(?1)")?;
            for u in keep {
                ins.execute([u])?;
            }
        }
        let n = tx.execute(
            "DELETE FROM messages WHERE account_id=?1 AND folder=?2
               AND (uid_validity<>?3 OR uid NOT IN (SELECT uid FROM keep_uids))",
            params![account_id, folder, uid_validity],
        )?;
        tx.commit()?;
        Ok(n)
    }

    pub fn messages(&self, account_id: i64) -> Result<Vec<MessageRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT folder,uid_validity,uid,message_id,from_addr,from_name,from_domain,subject,date,
                    size_bytes,is_seen,is_flagged,is_answered,gmail_category,list_unsub_raw,
                    list_unsub_post,auth_dkim,auth_spf,auth_dmarc
             FROM messages WHERE account_id=?1 ORDER BY date",
        )?;
        let rows = stmt.query_map([account_id], |r| {
            Ok(MessageRow {
                folder: r.get(0)?,
                uid_validity: r.get(1)?,
                uid: r.get(2)?,
                message_id: r.get(3)?,
                from_addr: r.get(4)?,
                from_name: r.get(5)?,
                from_domain: r.get(6)?,
                subject: r.get(7)?,
                date: r.get(8)?,
                size_bytes: r.get(9)?,
                seen: r.get(10)?,
                flagged: r.get(11)?,
                answered: r.get(12)?,
                gmail_category: r.get(13)?,
                list_unsub_raw: r.get(14)?,
                list_unsub_post: r.get(15)?,
                auth_dkim: r.get(16)?,
                auth_spf: r.get(17)?,
                auth_dmarc: r.get(18)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn recent_subjects(&self, account_id: i64, address: &str, n: usize) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT subject FROM messages WHERE account_id=?1 AND from_addr=?2 ORDER BY date DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![account_id, address, n as i64], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- sent recipients ------------------------------------------------------------

    pub fn replace_sent_recipients(&mut self, account_id: i64, addrs: &HashSet<String>) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM sent_recipients WHERE account_id=?1", [account_id])?;
        {
            let mut stmt = tx.prepare("INSERT OR IGNORE INTO sent_recipients(account_id,address) VALUES(?1,?2)")?;
            for a in addrs {
                stmt.execute(params![account_id, a])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn sent_recipients(&self, account_id: i64) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare("SELECT address FROM sent_recipients WHERE account_id=?1")?;
        let rows = stmt.query_map([account_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- senders --------------------------------------------------------------------

    /// Upsert scan stats; AI verdict columns are left untouched. Senders no longer present
    /// in the inbox are removed unless the user acted on them (status != 'active').
    pub fn replace_sender_stats(&mut self, account_id: i64, all: &[SenderStats]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO senders(account_id,address,domain,display_name,msg_count,unread_count,read_rate,
                   total_bytes,first_seen,last_seen,last_opened,replied_count,flagged_count,you_wrote_to,
                   transactional_ratio,gmail_category,unsub_method,unsub_target,safety,safety_reason,
                   never_touch,never_touch_reason,sample_snippet,body_unsub_url)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24)
                 ON CONFLICT(account_id,address) DO UPDATE SET
                   domain=excluded.domain, display_name=excluded.display_name, msg_count=excluded.msg_count,
                   unread_count=excluded.unread_count, read_rate=excluded.read_rate,
                   total_bytes=excluded.total_bytes, first_seen=excluded.first_seen,
                   last_seen=excluded.last_seen, last_opened=excluded.last_opened,
                   replied_count=excluded.replied_count, flagged_count=excluded.flagged_count,
                   you_wrote_to=excluded.you_wrote_to, transactional_ratio=excluded.transactional_ratio,
                   gmail_category=excluded.gmail_category, unsub_method=excluded.unsub_method,
                   unsub_target=excluded.unsub_target, safety=excluded.safety,
                   safety_reason=excluded.safety_reason, never_touch=excluded.never_touch,
                   never_touch_reason=excluded.never_touch_reason,
                   sample_snippet=COALESCE(excluded.sample_snippet, senders.sample_snippet),
                   body_unsub_url=COALESCE(excluded.body_unsub_url, senders.body_unsub_url)",
            )?;
            for s in all {
                stmt.execute(params![
                    account_id, s.address, s.domain, s.display_name, s.msg_count, s.unread_count,
                    s.read_rate, s.total_bytes as i64, s.first_seen, s.last_seen, s.last_opened,
                    s.replied_count, s.flagged_count, s.you_wrote_to, s.transactional_ratio,
                    s.gmail_category, s.unsub_method, s.unsub_target, s.safety, s.safety_reason,
                    s.never_touch, s.never_touch_reason, s.sample_snippet, s.body_unsub_url
                ])?;
            }
            tx.execute("CREATE TEMP TABLE IF NOT EXISTS keep_senders(address TEXT PRIMARY KEY)", [])?;
            tx.execute("DELETE FROM keep_senders", [])?;
            let mut ins = tx.prepare("INSERT OR IGNORE INTO keep_senders(address) VALUES(?1)")?;
            for s in all {
                ins.execute([&s.address])?;
            }
            tx.execute(
                "DELETE FROM senders WHERE account_id=?1 AND status='active'
                   AND address NOT IN (SELECT address FROM keep_senders)",
                [account_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Stored per-sender body samples, so a rescore doesn't need to refetch from Gmail.
    pub fn samples(&self, account_id: i64) -> Result<std::collections::HashMap<String, crate::mail::parse::BodySample>> {
        let mut stmt = self.conn.prepare(
            "SELECT address, sample_snippet, body_unsub_url FROM senders
             WHERE account_id=?1 AND (sample_snippet IS NOT NULL OR body_unsub_url IS NOT NULL)",
        )?;
        let rows = stmt.query_map([account_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                crate::mail::parse::BodySample {
                    snippet: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    body_unsub_url: r.get(2)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Update the values derived from stats + stored AI answers (no model call).
    pub fn update_derived(&self, sender_id: i64, why: &str, recommendation: &str, auto_eligible: bool, lock_reason: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE senders SET why_still_here=?2, recommendation=?3, auto_eligible=?4,
               never_touch = CASE WHEN ?5 IS NOT NULL THEN 1 ELSE never_touch END,
               never_touch_reason = COALESCE(never_touch_reason, ?5)
             WHERE id=?1",
            params![sender_id, why, recommendation, auto_eligible, lock_reason],
        )?;
        Ok(())
    }

    pub fn save_verdict(&self, sender_id: i64, v: &VerdictRow) -> Result<()> {
        self.conn.execute(
            "UPDATE senders SET category=?2, category_prob=?3, relevant=?4, salesiness=?5, decided_by=?6,
               analyst_reason=?7, jev_raw_json=?8, why_still_here=?9, recommendation=?10,
               auto_eligible=?11, model_used=?12, ai_cost=?13, classified_at=?14,
               never_touch = CASE WHEN ?15 IS NOT NULL THEN 1 ELSE never_touch END,
               never_touch_reason = COALESCE(never_touch_reason, ?15)
             WHERE id=?1",
            params![
                sender_id, v.category, v.category_prob, v.relevant, v.salesiness, v.decided_by,
                v.analyst_reason, v.jev_raw_json, v.why_still_here, v.recommendation, v.auto_eligible,
                v.model_used, v.ai_cost, now(), v.lock_reason
            ],
        )?;
        Ok(())
    }

    fn sender_from_row(r: &rusqlite::Row) -> rusqlite::Result<Sender> {
        let classified: Option<i64> = r.get("classified_at")?;
        let verdict = match classified {
            Some(_) => Some(VerdictRow {
                category: r.get("category")?,
                category_prob: r.get("category_prob")?,
                relevant: r.get("relevant")?,
                salesiness: r.get("salesiness")?,
                decided_by: r.get::<_, Option<String>>("decided_by")?.unwrap_or_default(),
                analyst_reason: r.get("analyst_reason")?,
                jev_raw_json: r.get("jev_raw_json")?,
                why_still_here: r.get::<_, Option<String>>("why_still_here")?.unwrap_or_default(),
                recommendation: r.get::<_, Option<String>>("recommendation")?.unwrap_or_default(),
                auto_eligible: r.get::<_, Option<bool>>("auto_eligible")?.unwrap_or(false),
                model_used: r.get::<_, Option<String>>("model_used")?.unwrap_or_default(),
                ai_cost: r.get::<_, Option<f64>>("ai_cost")?.unwrap_or(0.0),
                lock_reason: None,
            }),
            None => None,
        };
        Ok(Sender {
            id: r.get("id")?,
            status: r.get("status")?,
            user_decision: r.get("user_decision")?,
            acted_at: r.get("acted_at")?,
            verdict,
            stats: SenderStats {
                address: r.get("address")?,
                domain: r.get("domain")?,
                display_name: r.get("display_name")?,
                msg_count: r.get("msg_count")?,
                unread_count: r.get("unread_count")?,
                read_rate: r.get("read_rate")?,
                total_bytes: r.get::<_, i64>("total_bytes")? as u64,
                first_seen: r.get("first_seen")?,
                last_seen: r.get("last_seen")?,
                last_opened: r.get("last_opened")?,
                replied_count: r.get("replied_count")?,
                flagged_count: r.get("flagged_count")?,
                you_wrote_to: r.get("you_wrote_to")?,
                transactional_ratio: r.get("transactional_ratio")?,
                gmail_category: r.get("gmail_category")?,
                unsub_method: r.get("unsub_method")?,
                unsub_target: r.get("unsub_target")?,
                safety: r.get("safety")?,
                safety_reason: r.get("safety_reason")?,
                never_touch: r.get("never_touch")?,
                never_touch_reason: r.get("never_touch_reason")?,
                sample_snippet: r.get("sample_snippet")?,
                body_unsub_url: r.get("body_unsub_url")?,
            },
        })
    }

    /// `order`: "count" | "size" | "unread" | "recent".
    pub fn senders(&self, account_id: i64, order: &str, limit: usize, only_unclassified: bool) -> Result<Vec<Sender>> {
        let order_sql = match order {
            "size" => "total_bytes DESC",
            "unread" => "(msg_count - unread_count) * 1.0 / msg_count ASC, msg_count DESC",
            "recent" => "last_seen DESC",
            _ => "msg_count DESC, total_bytes DESC",
        };
        let filter = if only_unclassified { "AND classified_at IS NULL" } else { "" };
        let sql = format!("SELECT * FROM senders WHERE account_id=?1 {filter} ORDER BY {order_sql} LIMIT ?2");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![account_id, limit as i64], Self::sender_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// `(method, senders, messages, bytes)` for the P0 exit-criteria report.
    pub fn method_report(&self, account_id: i64) -> Result<Vec<(String, i64, i64, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT unsub_method, COUNT(*), SUM(msg_count), SUM(total_bytes) FROM senders
             WHERE account_id=?1 GROUP BY unsub_method ORDER BY COUNT(*) DESC",
        )?;
        let rows = stmt.query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- P1: decisions, runs, actions, attempts --------------------------------------

    pub fn sender_by_id(&self, id: i64) -> Result<Option<Sender>> {
        Ok(self.conn.query_row("SELECT * FROM senders WHERE id=?1", [id], Self::sender_from_row).optional()?)
    }

    /// Case-insensitive match on address, domain or display name.
    pub fn find_senders(&self, account_id: i64, pattern: &str) -> Result<Vec<Sender>> {
        let p = format!("%{}%", pattern.trim().to_lowercase());
        let mut stmt = self.conn.prepare(
            "SELECT * FROM senders WHERE account_id=?1 AND (lower(address) LIKE ?2 OR lower(domain) LIKE ?2
               OR lower(coalesce(display_name,'')) LIKE ?2) ORDER BY msg_count DESC",
        )?;
        let rows = stmt.query_map(params![account_id, p], Self::sender_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_user_decision(&self, sender_id: i64, decision: Option<&str>) -> Result<()> {
        self.conn.execute("UPDATE senders SET user_decision=?2 WHERE id=?1", params![sender_id, decision])?;
        Ok(())
    }

    pub fn set_sender_status(&self, sender_id: i64, status: &str, acted_at: Option<i64>) -> Result<()> {
        self.conn.execute(
            "UPDATE senders SET status=?2, acted_at=COALESCE(?3, acted_at) WHERE id=?1",
            params![sender_id, status, acted_at],
        )?;
        Ok(())
    }

    /// INBOX messages from `address` currently in the local index: `(count, newest date)`.
    pub fn inbox_count_from(&self, account_id: i64, address: &str, since: Option<i64>) -> Result<(i64, Option<i64>)> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*), MAX(date) FROM messages WHERE account_id=?1 AND from_addr=?2 AND date > ?3",
            params![account_id, address, since.unwrap_or(i64::MIN)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub fn delete_messages_from(&self, account_id: i64, address: &str, keep_uids: &[u32]) -> Result<usize> {
        let keep: Vec<String> = keep_uids.iter().map(u32::to_string).collect();
        let sql = if keep.is_empty() {
            "DELETE FROM messages WHERE account_id=?1 AND from_addr=?2".to_string()
        } else {
            format!("DELETE FROM messages WHERE account_id=?1 AND from_addr=?2 AND uid NOT IN ({})", keep.join(","))
        };
        Ok(self.conn.execute(&sql, params![account_id, address])?)
    }

    pub fn start_run(&self, account_id: i64, kind: &str, dry_run: bool) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO runs(account_id,kind,dry_run,started_at) VALUES(?1,?2,?3,?4)",
            params![account_id, kind, dry_run, now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn finish_run(&self, run_id: i64, summary: &str) -> Result<()> {
        self.conn.execute("UPDATE runs SET finished_at=?2, summary=?3 WHERE id=?1", params![run_id, now(), summary])?;
        Ok(())
    }

    pub fn last_run_id(&self, account_id: i64, kind: &str) -> Result<Option<i64>> {
        Ok(self.conn.query_row(
            "SELECT MAX(id) FROM runs WHERE account_id=?1 AND kind=?2 AND dry_run=0",
            params![account_id, kind],
            |r| r.get(0),
        )?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_attempt(
        &self, run_id: i64, account_id: i64, sender_id: i64, address: &str, method: &str,
        target: Option<&str>, http_status: Option<u16>, outcome: &str, detail: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO unsub_attempts(run_id,account_id,sender_id,address,method,target,http_status,outcome,final_page_text,attempted_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![run_id, account_id, sender_id, address, method, target, http_status, outcome, detail, now()],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_action(
        &self, run_id: i64, account_id: i64, kind: &str, sender_id: i64, address: &str,
        message_count: usize, bytes: u64, payload: &str,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO actions(run_id,account_id,kind,sender_id,address,message_count,bytes,undo_payload_json,created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![run_id, account_id, kind, sender_id, address, message_count as i64, bytes as i64, payload, now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn mark_action_undone(&self, action_id: i64) -> Result<()> {
        self.conn.execute("UPDATE actions SET undone_at=?2 WHERE id=?1", params![action_id, now()])?;
        Ok(())
    }

    fn action_from_row(r: &rusqlite::Row) -> rusqlite::Result<ActionRow> {
        Ok(ActionRow {
            id: r.get("id")?,
            run_id: r.get("run_id")?,
            kind: r.get("kind")?,
            sender_id: r.get("sender_id")?,
            address: r.get("address")?,
            message_count: r.get::<_, Option<i64>>("message_count")?.unwrap_or(0),
            bytes: r.get::<_, Option<i64>>("bytes")?.unwrap_or(0),
            payload: r.get::<_, Option<String>>("undo_payload_json")?.unwrap_or_default(),
            created_at: r.get("created_at")?,
            undone_at: r.get("undone_at")?,
        })
    }

    /// Actions for an account, newest first. `where_sql` is an extra trusted SQL condition.
    pub fn actions(&self, account_id: i64, where_sql: &str, limit: usize) -> Result<Vec<ActionRow>> {
        let sql = format!(
            "SELECT * FROM actions WHERE account_id=?1 AND ({where_sql}) ORDER BY id DESC LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![account_id, limit as i64], Self::action_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn attempts(&self, account_id: i64, limit: usize) -> Result<Vec<AttemptRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT run_id,address,method,target,http_status,outcome,final_page_text,attempted_at
             FROM unsub_attempts WHERE account_id=?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![account_id, limit as i64], |r| {
            Ok(AttemptRow {
                run_id: r.get(0)?,
                address: r.get(1)?,
                method: r.get(2)?,
                target: r.get(3)?,
                http_status: r.get(4)?,
                outcome: r.get(5)?,
                detail: r.get(6)?,
                attempted_at: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Addresses we emailed to unsubscribe, so they don't count as "you wrote to them".
    pub fn unsub_mailto_addresses(&self, account_id: i64) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT target FROM unsub_attempts WHERE account_id=?1 AND method='mailto' AND target IS NOT NULL",
        )?;
        let rows = stmt.query_map([account_id], |r| r.get::<_, String>(0))?;
        Ok(rows
            .filter_map(|r| r.ok())
            .filter_map(|t| crate::unsub::parse_mailto(&t).map(|m| m.to))
            .collect())
    }

    pub fn count_where(&self, account_id: i64, condition: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            &format!("SELECT COUNT(*) FROM senders WHERE account_id=?1 AND ({condition})"),
            [account_id],
            |r| r.get(0),
        )?)
    }
}
