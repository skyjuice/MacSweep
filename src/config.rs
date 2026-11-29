//! Constants, default settings and on-disk locations.

use std::path::PathBuf;

pub const APP_NAME: &str = "MacSweep";

/// Keychain service names. Secrets never touch SQLite or plain files.
pub const KEYCHAIN_SERVICE_GMAIL: &str = "com.skyjuice.macsweep.gmail";
pub const KEYCHAIN_SERVICE_OPENROUTER: &str = "com.skyjuice.macsweep.openrouter";
pub const KEYCHAIN_ACCOUNT_OPENROUTER: &str = "default";

pub const OPENROUTER_BASE: &str = "https://openrouter.ai";
pub const DEFAULT_JEV_MODEL: &str = "typesafe/jev-1.13";
/// Cheap generative model used only when Jev is unsure or an action needs reasoning.
pub const DEFAULT_ANALYST_MODEL: &str = "anthropic/claude-haiku-5.5";

pub const GMAIL_IMAP_HOST: &str = "imap.gmail.com";
pub const GMAIL_IMAP_PORT: u16 = 993;

pub const DEFAULT_SCAN_DAYS: u32 = 365;
pub const DEFAULT_SCAN_MAX: usize = 5000;

/// Keys in the `settings` table.
pub mod keys {
    pub const ACCOUNT_EMAIL: &str = "account.email";
    pub const JEV_MODEL: &str = "ai.jev_model";
    pub const ANALYST_MODEL: &str = "ai.analyst_model";
    pub const ONBOARDED_AT: &str = "onboarding.completed_at";
}

/// `~/Library/Application Support/MacSweep/macsweep.sqlite`
pub fn default_db_path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_NAME)
        .join("macsweep.sqlite")
}
