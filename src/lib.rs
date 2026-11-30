//! MacSweep core library.
//!
//! P0 spike: Gmail IMAP onboarding (app password → Keychain), read-only inbox scan into
//! local SQLite, unsubscribe-method detection, deterministic safety gates, and sender
//! classification with Jev (OpenRouter Decisions) paired with a cheap "analyst" chat model.
//!
//! P1: `clean` (one-click / mailto unsubscribe, archive with undo, action log).
//!
//! The CLI (`src/main.rs`) and the future Liquid Glass UI both drive these modules.

pub mod ai;
pub mod app;
pub mod classify;
pub mod clean;
pub mod config;
pub mod mail;
pub mod onboarding;
pub mod safety;
pub mod scan;
pub mod secrets;
pub mod store;
pub mod unsub;
