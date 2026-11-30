//! Secret storage in the macOS Keychain (generic passwords).
//!
//! Environment overrides exist only for headless testing:
//! `MACSWEEP_APP_PASSWORD` (Gmail app password) and `OPENROUTER_API_KEY`.

use crate::config::{
    KEYCHAIN_ACCOUNT_OPENROUTER, KEYCHAIN_SERVICE_GMAIL, KEYCHAIN_SERVICE_OPENROUTER,
};
use anyhow::{Context, Result};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};

/// errSecItemNotFound
const ITEM_NOT_FOUND: i32 = -25300;

fn get(service: &str, account: &str) -> Result<Option<String>> {
    match get_generic_password(service, account) {
        Ok(bytes) => Ok(Some(String::from_utf8(bytes).context("Keychain item is not UTF-8")?)),
        Err(e) if e.code() == ITEM_NOT_FOUND => Ok(None),
        Err(e) => Err(anyhow::anyhow!("Keychain read failed ({service}): {e}")),
    }
}

fn set(service: &str, account: &str, secret: &str) -> Result<()> {
    set_generic_password(service, account, secret.as_bytes())
        .map_err(|e| anyhow::anyhow!("Keychain write failed ({service}): {e}"))
}

fn delete(service: &str, account: &str) -> Result<bool> {
    match delete_generic_password(service, account) {
        Ok(()) => Ok(true),
        Err(e) if e.code() == ITEM_NOT_FOUND => Ok(false),
        Err(e) => Err(anyhow::anyhow!("Keychain delete failed ({service}): {e}")),
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

pub fn gmail_app_password(email: &str) -> Result<Option<String>> {
    if let Some(v) = env_nonempty("MACSWEEP_APP_PASSWORD") {
        return Ok(Some(v));
    }
    get(KEYCHAIN_SERVICE_GMAIL, email)
}

pub fn set_gmail_app_password(email: &str, app_password: &str) -> Result<()> {
    set(KEYCHAIN_SERVICE_GMAIL, email, app_password)
}

pub fn delete_gmail_app_password(email: &str) -> Result<bool> {
    delete(KEYCHAIN_SERVICE_GMAIL, email)
}

pub fn openrouter_key() -> Result<Option<String>> {
    if let Some(v) = env_nonempty("OPENROUTER_API_KEY") {
        return Ok(Some(v));
    }
    get(KEYCHAIN_SERVICE_OPENROUTER, KEYCHAIN_ACCOUNT_OPENROUTER)
}

pub fn set_openrouter_key(key: &str) -> Result<()> {
    set(KEYCHAIN_SERVICE_OPENROUTER, KEYCHAIN_ACCOUNT_OPENROUTER, key)
}

pub fn delete_openrouter_key() -> Result<bool> {
    delete(KEYCHAIN_SERVICE_OPENROUTER, KEYCHAIN_ACCOUNT_OPENROUTER)
}
