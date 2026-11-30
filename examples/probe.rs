//! Live probe with bogus credentials: checks TLS to Gmail, error mapping, and that the
//! OpenRouter endpoints exist. Sends no real user data.
fn main() {
    match macsweep::onboarding::test_gmail("macsweep-probe@example.com", "abcdefghijklmnop") {
        Ok(_) => println!("gmail: unexpected success"),
        Err((p, m)) => println!("gmail: {p:?}\n{m}\n"),
    }
    match macsweep::onboarding::test_openrouter("sk-or-v1-invalid") {
        Ok(i) => println!("key: unexpected ok {}", i.summary()),
        Err(e) => println!("key: {e:#}\n"),
    }
    match macsweep::ai::jev::JevClient::new("sk-or-v1-invalid", "typesafe/jev-1.13").ping() {
        Ok(_) => println!("jev: unexpected ok"),
        Err(e) => println!("jev: {e:#}"),
    }
}
