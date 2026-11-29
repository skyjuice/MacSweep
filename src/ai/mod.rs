//! AI over OpenRouter: Jev (typed decisions, runs on everything) + a cheap generative
//! "analyst" model (escalations and actions that need reasoning). One API key for both.

pub mod analyst;
pub mod config;
pub mod jev;
pub mod openrouter;
