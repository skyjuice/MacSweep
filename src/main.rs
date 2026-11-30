//! `macsweep`: P0 command-line driver. The Liquid Glass app (P1) wraps the same library.

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use macsweep::ai::analyst::AnalystClient;
use macsweep::ai::config::{self as aiconfig, AiConfig};
use macsweep::ai::jev::JevClient;
use macsweep::classify::{fmt_date, Classifier};
use macsweep::config::{self, keys};
use macsweep::mail::gmail_imap::GmailImap;
use macsweep::mail::parse::truncate_chars;
use macsweep::onboarding::{self, Step};
use macsweep::scan::{run_scan, Progress, ScanOptions};
use macsweep::secrets;
use macsweep::store::{now, Sender, Store};
use macsweep::unsub::UnsubMethod;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "macsweep", version, about = "Find promo senders in Gmail, see how to unsubscribe, and clean up.")]
struct Cli {
    /// SQLite database path (default: ~/Library/Application Support/MacSweep/macsweep.sqlite)
    #[arg(long, global = true)]
    db: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the MacSweep app window (default when no command is given)
    App {
        /// Close automatically after N ms (startup smoke test)
        #[arg(long, hide = true)]
        smoke_ms: Option<u64>,
    },
    /// Guided setup: Gmail App Password + OpenRouter key → macOS Keychain
    Onboard {
        #[arg(long)]
        email: Option<String>,
    },
    /// Read-only inbox scan (headers + one sample body per sender) into SQLite
    Scan {
        #[arg(long, default_value_t = config::DEFAULT_SCAN_DAYS)]
        days: u32,
        #[arg(long, default_value_t = config::DEFAULT_SCAN_MAX)]
        max: usize,
        /// Skip sample bodies (faster; no snippets / body-link detection)
        #[arg(long)]
        no_bodies: bool,
    },
    /// Summary: unsubscribe methods, safety, locks, AI verdicts
    Report,
    /// List senders with their unsubscribe method and verdict
    Senders {
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// count | size | unread | recent
        #[arg(long, default_value = "count")]
        sort: String,
    },
    /// Classify unclassified senders with Jev (escalating to the analyst model when unsure)
    Classify {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Jev only, never call the analyst model
        #[arg(long)]
        no_analyst: bool,
        /// Print the exact text sent to the model for each sender
        #[arg(long)]
        show_state: bool,
        /// Re-classify already classified senders too
        #[arg(long)]
        all: bool,
    },
    /// AI configuration: models, thresholds, budget, OpenRouter key
    Ai {
        #[command(subcommand)]
        cmd: Option<AiCmd>,
    },
    /// Unsubscribe + archive. Always shows the plan first; `--dry-run` stops there.
    Clean {
        /// Show the plan only; change nothing
        #[arg(long)]
        dry_run: bool,
        /// Only senders meeting every auto-unsubscribe criterion
        #[arg(long)]
        auto_only: bool,
        /// Only senders matching this (address/domain/name); repeatable
        #[arg(long = "sender")]
        include: Vec<String>,
        /// Skip senders matching this; repeatable
        #[arg(long)]
        exclude: Vec<String>,
        /// At most N senders
        #[arg(long)]
        limit: Option<usize>,
        /// Open "unsubscribe page" links in your browser so you can finish them
        #[arg(long)]
        open_pages: bool,
        /// Don't ask for confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Put archived mail back in the INBOX (the sender is then kept)
    Undo {
        /// Undo the last clean run
        #[arg(long)]
        last: bool,
        /// Undo a specific run id (see `history`)
        #[arg(long)]
        run: Option<i64>,
        /// Undo everything archived for senders matching this
        #[arg(long = "sender")]
        sender: Option<String>,
        #[arg(long)]
        yes: bool,
    },
    /// What MacSweep did: unsubscribe attempts and archive actions
    History {
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Override the decision for senders matching a pattern: unsubscribe | block | keep | auto
    Decide {
        pattern: String,
        decision: String,
        /// Apply to every match without asking
        #[arg(long)]
        yes: bool,
    },
    /// Recompute stats, safety and recommendations from stored data (no Gmail or AI calls)
    Rescore,
    /// Check Keychain items, Gmail login, OpenRouter key and both models
    Doctor,
    /// Remove MacSweep's secrets from the Keychain
    Forget {
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum AiCmd {
    /// Show all AI settings, their defaults and the key status (default)
    Show,
    /// Change one setting, e.g. `macsweep ai set analyst_model none`
    Set { key: String, value: String },
    /// Reset one setting (or all) to defaults
    Reset { key: Option<String> },
    /// Set up or replace the OpenRouter key (walks you through creating an account if needed)
    Key,
    /// Re-pick and test the Jev / analyst models
    Models,
    /// Verify the key and ping both models
    Test,
    /// Print the OpenRouter sign-up guide without changing anything
    Guide,
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("\n✗ {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    let db_path = cli.db.clone().unwrap_or_else(config::default_db_path);
    let cmd = cli.cmd.unwrap_or(Cmd::App { smoke_ms: None });
    if let Cmd::App { smoke_ms } = cmd {
        return macsweep::app::run(db_path, smoke_ms).map_err(anyhow::Error::msg);
    }
    let mut store = Store::open(&db_path)?;
    match cmd {
        Cmd::App { .. } => unreachable!(),
        Cmd::Onboard { email } => onboard(&store, email),
        Cmd::Scan { days, max, no_bodies } => scan(&mut store, ScanOptions { days, max, bodies: !no_bodies }),
        Cmd::Report => report(&store),
        Cmd::Senders { limit, sort } => senders(&store, limit, &sort),
        Cmd::Classify { limit, no_analyst, show_state, all } => classify(&store, limit, no_analyst, show_state, all),
        Cmd::Ai { cmd } => ai(&store, cmd.unwrap_or(AiCmd::Show)),
        Cmd::Clean { dry_run, auto_only, include, exclude, limit, open_pages, yes } => clean(
            &store,
            macsweep::clean::Selection { auto_only, include, exclude, limit },
            dry_run,
            open_pages,
            yes,
        ),
        Cmd::Undo { last, run, sender, yes } => undo(&store, last, run, sender, yes),
        Cmd::History { limit } => history(&store, limit),
        Cmd::Decide { pattern, decision, yes } => decide(&store, &pattern, &decision, yes),
        Cmd::Rescore => {
            let (_, id) = account(&store)?;
            let cfg = AiConfig::load(&store)?;
            let n = macsweep::classify::rescore(&mut store, id, &cfg)?;
            println!("{} rescored all senders ({n} with AI verdicts) using current rules and settings", green("✓"));
            Ok(())
        }
        Cmd::Doctor => doctor(&store, &db_path),
        Cmd::Forget { yes } => forget(&store, yes),
    }
}

// ---------------------------------------------------------------------------------------
// small terminal helpers

fn bold(s: &str) -> String {
    format!("\x1b[1m{s}\x1b[0m")
}
fn dim(s: &str) -> String {
    format!("\x1b[2m{s}\x1b[0m")
}
fn green(s: &str) -> String {
    format!("\x1b[32m{s}\x1b[0m")
}
fn yellow(s: &str) -> String {
    format!("\x1b[33m{s}\x1b[0m")
}
fn red(s: &str) -> String {
    format!("\x1b[31m{s}\x1b[0m")
}

fn prompt(label: &str, default: Option<&str>) -> Result<String> {
    match default {
        Some(d) if !d.is_empty() => print!("{label} [{d}]: "),
        _ => print!("{label}: "),
    }
    io::stdout().flush()?;
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line)? == 0 {
        bail!("input closed");
    }
    let v = line.trim().to_string();
    Ok(if v.is_empty() { default.unwrap_or("").to_string() } else { v })
}

fn confirm(label: &str, default_yes: bool) -> Result<bool> {
    let hint = if default_yes { "Y/n" } else { "y/N" };
    let v = prompt(&format!("{label} ({hint})"), None)?.to_ascii_lowercase();
    Ok(if v.is_empty() { default_yes } else { v.starts_with('y') })
}

fn secret(label: &str) -> Result<String> {
    Ok(rpassword::prompt_password(format!("{label}: "))?.trim().to_string())
}

fn open_url(url: &str) {
    let _ = std::process::Command::new("open").arg(url).status();
}

fn step_header(n: usize, total: usize, step: Step) {
    let c = onboarding::copy(step);
    println!("\n{} {}", dim(&format!("[{n}/{total}]")), bold(c.title));
    for line in c.body.lines() {
        println!("  {line}");
    }
}

fn offer_link(step: Step) -> Result<()> {
    if let Some((label, url)) = onboarding::copy(step).link {
        if confirm(&format!("  {label} in your browser now?"), true)? {
            open_url(url);
            println!("  {}", dim(&format!("opened {url}")));
        } else {
            println!("  {}", dim(url));
        }
    }
    Ok(())
}

fn account(store: &Store) -> Result<(String, i64)> {
    let email = store
        .get_setting(keys::ACCOUNT_EMAIL)?
        .context("No Gmail account yet. Run `macsweep onboard` first.")?;
    let id = store.ensure_account("gmail", &email)?;
    Ok((email, id))
}

fn app_password(email: &str) -> Result<String> {
    secrets::gmail_app_password(email)?
        .with_context(|| format!("No App Password in Keychain for {email}. Run `macsweep onboard`."))
}

fn openrouter_key() -> Result<String> {
    secrets::openrouter_key()?.context("No OpenRouter key in Keychain. Run `macsweep onboard`.")
}

fn print_guide_step(c: &onboarding::StepCopy) {
    println!("\n  {}", bold(c.title));
    for line in textwrap(c.body, 92) {
        println!("    {line}");
    }
}

fn textwrap(s: &str, width: usize) -> Vec<String> {
    let mut out = vec![];
    for para in s.lines() {
        let mut line = String::new();
        for w in para.split_whitespace() {
            if !line.is_empty() && line.chars().count() + 1 + w.chars().count() > width {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(w);
        }
        out.push(line);
    }
    out
}

/// Walk a new user through OpenRouter sign-up → credit → key, opening each page.
fn openrouter_guide(interactive: bool) -> Result<()> {
    for c in onboarding::OPENROUTER_GUIDE {
        print_guide_step(c);
        if let Some((label, url)) = c.link {
            if interactive {
                if confirm(&format!("    {label} in your browser?"), true)? {
                    open_url(url);
                }
                prompt("    Press Enter when this step is done", Some(""))?;
            } else {
                println!("    {}", dim(url));
            }
        }
    }
    Ok(())
}

/// Get a working OpenRouter key into the Keychain. Returns the key.
fn openrouter_setup(offer_reuse: bool) -> Result<String> {
    let mut key = None;
    if offer_reuse {
        if let Some(k) = secrets::openrouter_key()? {
            if confirm(&format!("  Use the saved OpenRouter key ({})?", onboarding::mask_key(&k)), true)? {
                key = Some(k);
            }
        }
    }
    if key.is_none() && !confirm("  Do you already have an OpenRouter API key?", false)? {
        openrouter_guide(true)?;
    }
    loop {
        let k = match key.take() {
            Some(k) => k,
            None => {
                let raw = secret("  Paste your OpenRouter API key, starts with sk-or-v1- (input hidden)")?;
                match onboarding::check_openrouter_key_format(&raw) {
                    Ok(k) => k,
                    Err(msg) => {
                        println!("  {}", red(&msg));
                        if !confirm("  Show the sign-up guide?", false)? {
                            continue;
                        }
                        openrouter_guide(true)?;
                        continue;
                    }
                }
            }
        };
        print!("  Checking key with OpenRouter … ");
        io::stdout().flush()?;
        match onboarding::test_openrouter(&k) {
            Ok(info) => {
                println!("{}", green(&format!("✓ {}", info.summary())));
                for w in onboarding::key_warnings(&info) {
                    println!("  {}", yellow(&format!("! {w}")));
                }
                secrets::set_openrouter_key(&k)?;
                println!("  {}", dim("Key saved to macOS Keychain (com.skyjuice.macsweep.openrouter)"));
                return Ok(k);
            }
            Err(e) => {
                println!("{}", red("✗"));
                println!("  {}", yellow(&format!("{e:#}")));
                if !confirm("  Try another key?", true)? {
                    bail!("OpenRouter not set up. Run `macsweep ai key` when ready.");
                }
            }
        }
    }
}

/// Pick + ping Jev and the analyst model, persisting the choices.
fn models_setup(store: &Store, key: &str) -> Result<()> {
    let cur = AiConfig::load(store)?;
    loop {
        let jev = prompt("  Jev model slug", Some(&cur.jev_model))?;
        let jev = match aiconfig::validate("jev_model", &jev) {
            Ok(v) => v,
            Err(e) => {
                println!("  {}", red(&format!("{e:#}")));
                continue;
            }
        };
        print!("  Pinging {jev} (Decisions API) … ");
        io::stdout().flush()?;
        match JevClient::new(key, &jev).ping() {
            Ok(d) => {
                println!("{}", green(&format!("✓ answered ({} answer(s), cost ${:.6})", d.answers.len(), d.cost)));
                AiConfig::set(store, "jev_model", &jev)?;
                break;
            }
            Err(e) => {
                println!("{}", red("✗"));
                println!("  {}", yellow(&format!("{e:#}")));
                if !confirm("  Try a different slug? (e.g. typesafe/jev-1.14)", true)? {
                    AiConfig::set(store, "jev_model", &jev)?;
                    println!("  {}", yellow("Saved anyway. `macsweep classify` will fail until this works."));
                    break;
                }
            }
        }
    }
    loop {
        let analyst = prompt(
            "  Analyst model slug (cheap chat model, or \"none\")",
            Some(cur.analyst_model.as_deref().unwrap_or("none")),
        )?;
        let analyst = match aiconfig::validate("analyst_model", &analyst) {
            Ok(v) => v,
            Err(e) => {
                println!("  {}", red(&format!("{e:#}")));
                continue;
            }
        };
        if analyst == "none" {
            AiConfig::set(store, "analyst_model", "none")?;
            println!("  {}", dim("Analyst disabled: unsure senders stay as 'review'."));
            break;
        }
        print!("  Pinging {analyst} … ");
        io::stdout().flush()?;
        match AnalystClient::new(key, &analyst).ping() {
            Ok(c) => {
                println!("{}", green(&format!("✓ ok (cost ${:.6})", c.cost)));
                AiConfig::set(store, "analyst_model", &analyst)?;
                break;
            }
            Err(e) => {
                println!("{}", red("✗"));
                println!("  {}", yellow(&format!("{e:#}")));
                if !confirm("  Try a different slug?", true)? {
                    AiConfig::set(store, "analyst_model", "none")?;
                    println!("  {}", dim("Analyst disabled for now. Re-enable with `macsweep ai models`."));
                    break;
                }
            }
        }
    }
    let budget = AiConfig::load(store)?.max_cost_per_run;
    println!("  {}", dim(&format!("Budget guard: a classify run stops after ${budget:.2} (`macsweep ai set max_cost_per_run …`)")));
    Ok(())
}

// ---------------------------------------------------------------------------------------
// onboard

fn onboard(store: &Store, email_arg: Option<String>) -> Result<()> {
    const TOTAL: usize = 7;
    step_header(1, TOTAL, Step::Welcome);
    prompt("  Press Enter to continue", Some(""))?;

    // Email
    let existing = store.get_setting(keys::ACCOUNT_EMAIL)?;
    let email = loop {
        let raw = match &email_arg {
            Some(e) => e.clone(),
            None => prompt("\n  Your Gmail address", existing.as_deref())?,
        };
        match onboarding::validate_email(&raw) {
            Ok(e) => break e,
            Err(msg) if email_arg.is_none() => println!("  {}", red(&msg)),
            Err(msg) => bail!(msg),
        }
    };

    // 2-Step Verification
    step_header(2, TOTAL, Step::TwoStep);
    if !confirm("  Is 2-Step Verification already ON for this account?", true)? {
        offer_link(Step::TwoStep)?;
        prompt("  Turn it on, then press Enter to continue", Some(""))?;
    }

    // App Password + connection test (retry loop)
    let mut have_existing = secrets::gmail_app_password(&email)?.is_some();
    let mut attempts = 0;
    let inbox = loop {
        attempts += 1;
        let app_pw = if have_existing && attempts == 1 && confirm("\n  An App Password is already saved for this account. Re-use it?", true)? {
            secrets::gmail_app_password(&email)?.unwrap()
        } else {
            step_header(3, TOTAL, Step::AppPassword);
            offer_link(Step::AppPassword)?;
            loop {
                let raw = secret("  Paste the 16-letter App Password (input hidden)")?;
                match onboarding::normalize_app_password(&raw) {
                    Ok(p) => break p,
                    Err(msg) => println!("  {}", red(&msg)),
                }
            }
        };
        step_header(4, TOTAL, Step::TestConnection);
        print!("  Signing in to imap.gmail.com … ");
        io::stdout().flush()?;
        match onboarding::test_gmail(&email, &app_pw) {
            Ok(check) => {
                println!("{}", green(&format!("✓ connected · {} emails in INBOX", check.inbox_count)));
                secrets::set_gmail_app_password(&email, &app_pw)?;
                println!("  {}", dim("App Password saved to macOS Keychain (com.skyjuice.macsweep.gmail)"));
                break check.inbox_count;
            }
            Err((_, explanation)) => {
                println!("{}", red("✗"));
                println!("  {}", yellow(&explanation));
                have_existing = false;
                if attempts >= 3 || !confirm("  Try again with a new App Password?", true)? {
                    bail!("Gmail connection not set up. Re-run `macsweep onboard` when ready.");
                }
            }
        }
    };
    store.set_setting(keys::ACCOUNT_EMAIL, &email)?;
    store.ensure_account("gmail", &email)?;

    // OpenRouter (account guide + key) and AI models
    step_header(5, TOTAL, Step::OpenRouterKey);
    let key = openrouter_setup(true)?;
    step_header(6, TOTAL, Step::Models);
    models_setup(store, &key)?;

    store.set_setting(keys::ONBOARDED_AT, &now().to_string())?;
    step_header(7, TOTAL, Step::Done);
    println!("  Account   {email}  ({inbox} emails in INBOX)");
    println!("  Secrets   macOS Keychain → search \"macsweep\" in Keychain Access");
    println!("  Revoke    Gmail: {}   OpenRouter: {}", onboarding::APP_PASSWORDS_URL, onboarding::OPENROUTER_KEYS_URL);
    println!("\n  Next:  {}   then  {}   then  {}", bold("macsweep scan"), bold("macsweep report"), bold("macsweep classify --limit 20"));
    Ok(())
}

// ---------------------------------------------------------------------------------------
// scan / report / senders

fn scan(store: &mut Store, opts: ScanOptions) -> Result<()> {
    let (email, account_id) = account(store)?;
    let pw = app_password(&email)?;
    eprint!("Connecting to Gmail ({email}) … ");
    let mut gmail = GmailImap::connect(&email, &pw).map_err(|e| anyhow::anyhow!(onboarding::explain_imap_error(&e).1))?;
    eprintln!("ok");
    let started = std::time::Instant::now();
    let mut progress = |p: Progress| match p {
        Progress::Listed { total } => eprintln!("Found {total} emails in INBOX from the last {} days (max {})", opts.days, opts.max),
        Progress::Headers { done, total } => eprint!("\r  headers {done}/{total}   "),
        Progress::Bodies { done, total } => eprint!("\r  sample bodies {done}/{total}   "),
        Progress::SentMail => eprintln!("\n  reading Sent Mail recipients (never-touch signal)"),
        Progress::Saving => eprintln!("  aggregating senders"),
    };
    let r = run_scan(&mut gmail, store, account_id, &opts, &mut progress)?;
    gmail.logout();
    let cfg = AiConfig::load(store)?;
    macsweep::classify::rescore(store, account_id, &cfg)?;
    println!(
        "\n{} {} emails · {} senders · {:.1}s{}",
        green("✓ Scan complete:"),
        r.messages,
        r.senders,
        started.elapsed().as_secs_f32(),
        if r.unparsable > 0 { format!(" · {} unparsable skipped", r.unparsable) } else { String::new() }
    );
    println!("Next: {}", bold("macsweep report"));
    Ok(())
}

fn pct(a: i64, b: i64) -> String {
    if b == 0 { "0%".into() } else { format!("{:.0}%", a as f64 * 100.0 / b as f64) }
}

fn mb(bytes: i64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

fn report(store: &Store) -> Result<()> {
    let (email, id) = account(store)?;
    let rows = store.method_report(id)?;
    let total_s: i64 = rows.iter().map(|r| r.1).sum();
    let total_m: i64 = rows.iter().map(|r| r.2).sum();
    if total_s == 0 {
        bail!("No scan data yet. Run `macsweep scan`.");
    }
    let last = store.last_scan_at(id)?.map(fmt_date).unwrap_or_else(|| "?".into());
    println!("{}  {email} · last scan {last}\n", bold("MacSweep report"));
    println!("{}", bold("Can it be unsubscribed?"));
    println!("  {:<28} {:>8} {:>7} {:>9} {:>7} {:>10}", "method", "senders", "%", "emails", "%", "size");
    for (method, s, m, b) in &rows {
        let label = UnsubMethod::parse(method).label();
        println!("  {:<28} {:>8} {:>7} {:>9} {:>7} {:>10}", label, s, pct(*s, total_s), m, pct(*m, total_m), mb(*b));
    }
    let auto = store.count_where(id, "unsub_method IN ('oneclick','mailto')")?;
    println!("  → {} of senders can be unsubscribed without a browser\n", bold(&pct(auto, total_s)));

    println!("{}", bold("Safety gates (deterministic)"));
    let suspect = store.count_where(id, "safety='suspect'")?;
    let locked = store.count_where(id, "never_touch=1")?;
    println!("  {suspect} suspect senders → block-only, never clicked");
    println!("  {locked} never-touch senders (you wrote/replied/starred, or receipts/OTP)\n");

    let acted = store.count_where(id, "status <> 'active'")?;
    if acted > 0 {
        println!("{}", bold("Clean-up so far"));
        for (st, label) in [
            ("unsubscribed", "unsubscribed"),
            ("needs_user", "need you to finish on their site"),
            ("blocked", "blocked (archive only)"),
            ("unsub_failed", "unsubscribe failed (mail archived)"),
            ("ignored_unsub", "ignored your unsubscribe → blocked"),
        ] {
            let n = store.count_where(id, &format!("status='{st}'"))?;
            if n > 0 {
                println!("  {n:>4}  {label}");
            }
        }
        println!();
    }
    let classified = store.count_where(id, "classified_at IS NOT NULL")?;
    println!("{}  {classified}/{total_s} senders classified", bold("AI verdicts"));
    if classified > 0 {
        for rec in ["unsubscribe", "block", "review", "keep"] {
            let n = store.count_where(id, &format!("recommendation='{rec}'"))?;
            println!("  {:<12} {n}", rec);
        }
        let auto_ok = store.count_where(id, "auto_eligible=1")?;
        let escalated = store.count_where(id, "decided_by='jev+analyst'")?;
        println!("  auto-eligible (level 2 criteria): {auto_ok}");
        println!("  escalated to analyst: {escalated}");
        println!("\nNext: {}", bold("macsweep clean --dry-run"));
    } else {
        println!("  Run {} to classify the top senders.", bold("macsweep classify --limit 20"));
    }
    Ok(())
}

fn rec_badge(s: &Sender) -> String {
    match &s.verdict {
        None => dim("unclassified"),
        Some(v) => {
            let base = match v.recommendation.as_str() {
                "unsubscribe" => green("→ UNSUBSCRIBE"),
                "block" => red("→ BLOCK & TRASH"),
                "keep" => dim("→ keep"),
                _ => yellow("→ review"),
            };
            if v.auto_eligible { format!("{base} {}", green("(auto ✓)")) } else { base }
        }
    }
}

fn print_sender(i: usize, s: &Sender) {
    let st = &s.stats;
    let name = st.display_name.as_deref().unwrap_or("");
    let safety = if st.safety == "safe" { green("safe") } else { red("suspect") };
    let lock = if st.never_touch { format!(" · 🔒 {}", st.never_touch_reason.as_deref().unwrap_or("")) } else { String::new() };
    println!(
        "{:>3}. {:>5}  {} {}",
        i + 1,
        st.msg_count,
        bold(&truncate_chars(name, 32)),
        dim(&format!("<{}>", st.address))
    );
    println!(
        "            {} · opened {:.0}% · {} · {}{} · {}",
        st.gmail_category.as_deref().unwrap_or("?"),
        st.read_rate * 100.0,
        UnsubMethod::parse(&st.unsub_method).label(),
        safety,
        lock,
        rec_badge(s)
    );
    if let Some(v) = &s.verdict {
        println!("            {}", dim(&truncate_chars(&v.why_still_here, 160)));
    }
}

fn senders(store: &Store, limit: usize, sort: &str) -> Result<()> {
    let (_, id) = account(store)?;
    let list = store.senders(id, sort, limit, false)?;
    if list.is_empty() {
        bail!("No senders yet. Run `macsweep scan`.");
    }
    for (i, s) in list.iter().enumerate() {
        print_sender(i, s);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// classify

fn classify(store: &Store, limit: usize, no_analyst: bool, show_state: bool, all: bool) -> Result<()> {
    let (_, id) = account(store)?;
    let key = openrouter_key()?;
    let cfg = AiConfig::load(store)?;
    let jev_model = cfg.jev_model.clone();
    let jev = JevClient::new(&key, &jev_model);
    let analyst = if no_analyst { None } else { cfg.analyst_model.as_ref().map(|m| AnalystClient::new(&key, m)) };
    let mut classifier = Classifier { jev: &jev, analyst: analyst.as_ref(), cfg: &cfg };
    let mut analyst_failures_in_a_row = 0;

    let list = store.senders(id, "count", limit, !all)?;
    if list.is_empty() {
        println!("Nothing to classify (all top senders done). Use --all to redo, or scan again.");
        return Ok(());
    }
    println!(
        "Classifying {} senders with {}{}\n",
        list.len(),
        bold(&jev_model),
        analyst.as_ref().map(|a| format!(" (+ analyst {} when unsure)", a.model)).unwrap_or_default()
    );
    let (mut cost, mut escalated, mut failed) = (0.0, 0, 0);
    let mut done = 0;
    for (i, s) in list.iter().enumerate() {
        if cost >= cfg.max_cost_per_run {
            println!(
                "\n{}",
                yellow(&format!(
                    "Budget guard: stopped after ${cost:.4} (limit ${:.2}). Raise it with `macsweep ai set max_cost_per_run <usd>`.",
                    cfg.max_cost_per_run
                ))
            );
            break;
        }
        done += 1;
        let subjects = store.recent_subjects(id, &s.stats.address, 5)?;
        if show_state {
            println!("{}", dim(&macsweep::classify::build_state(&s.stats, &subjects)));
        }
        match classifier.classify(s, &subjects) {
            Ok(out) => {
                store.save_verdict(s.id, &out.row)?;
                cost += out.row.ai_cost;
                let mut updated = s.clone();
                updated.verdict = Some(out.row.clone());
                print_sender(i, &updated);
                if let Some(why) = &out.escalated {
                    escalated += 1;
                    match (&out.analyst_error, classifier.analyst) {
                        (Some(err), _) => {
                            analyst_failures_in_a_row += 1;
                            println!("            {}", yellow(&format!("↳ unsure ({why}); analyst failed, kept Jev's answer: {}", truncate_chars(err, 140))));
                        }
                        (None, Some(_)) => {
                            analyst_failures_in_a_row = 0;
                            println!("            {}", dim(&format!("↳ unsure ({why}), decided by analyst")));
                        }
                        (None, None) => println!("            {}", dim(&format!("↳ unsure ({why}), no analyst configured"))),
                    }
                    if analyst_failures_in_a_row >= 3 && classifier.analyst.is_some() {
                        classifier.analyst = None;
                        println!(
                            "\n{}\n",
                            yellow("Analyst failed 3 times in a row. Continuing with Jev only. Check it with `macsweep ai test`, or pick another model with `macsweep ai models`.")
                        );
                    }
                }
            }
            Err(e) => {
                failed += 1;
                println!("{:>3}. {} {}", i + 1, s.stats.address, red(&format!("✗ {e:#}")));
                if failed >= 3 && failed == i + 1 {
                    bail!("First {failed} calls failed. Check `macsweep doctor`.");
                }
            }
        }
    }
    println!(
        "\n{} {} classified · {} escalated · {} failed · cost ${:.5} (≈ ${:.5}/sender)",
        green("✓"),
        done - failed,
        escalated,
        failed,
        cost,
        if done > failed { cost / (done - failed) as f64 } else { 0.0 }
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// clean / undo / history / decide

fn clean(store: &Store, sel: macsweep::clean::Selection, dry_run: bool, open_pages: bool, yes: bool) -> Result<()> {
    use macsweep::clean::{execute, plan, LiveTransport, Step};
    let (email, id) = account(store)?;
    let items = plan(store, id, &sel)?;
    if items.is_empty() {
        println!("Nothing to clean. Every sender is kept, under review, or already handled.");
        println!("{}", dim("Tip: `macsweep senders --sort unread`, then `macsweep decide <sender> unsubscribe`."));
        return Ok(());
    }

    // ---- plan
    println!("{}  {}", bold("Clean plan"), dim("(old mail → Archive: out of the inbox, still in All Mail; starred mail is never moved)"));
    type Group = (&'static str, fn(&Step) -> bool);
    let groups: [Group; 5] = [
        ("One-click unsubscribe + archive", |s| matches!(s, Step::OneClick(_))),
        ("Unsubscribe by email (sent from your Gmail) + archive", |s| matches!(s, Step::Mailto(_))),
        ("Unsubscribe page (you finish it in the browser) + archive", |s| matches!(s, Step::Page(_))),
        ("Block: no safe unsubscribe, archive only", |s| matches!(s, Step::Block)),
        ("Sweep: new mail from senders handled before", |s| matches!(s, Step::Sweep)),
    ];
    let mut total_msgs = 0;
    for (title, pred) in groups {
        let g: Vec<_> = items.iter().filter(|i| pred(&i.step)).collect();
        if g.is_empty() {
            continue;
        }
        let n: i64 = g.iter().map(|i| i.indexed_messages).sum();
        total_msgs += n;
        println!("\n  {} {}", bold(title), dim(&format!("· {} senders · {} emails", g.len(), n)));
        for it in g.iter().take(12) {
            let st = &it.sender.stats;
            let auto = if it.auto_eligible { green(" auto✓") } else { String::new() };
            let who = if it.sender.user_decision.is_some() { yellow(" (your choice)") } else { String::new() };
            println!(
                "    {:>5}  {}{}{}{}",
                it.indexed_messages,
                truncate_chars(st.display_name.as_deref().unwrap_or(&st.address), 34),
                dim(&format!(" <{}>", st.address)),
                auto,
                who
            );
            if let Some(n) = &it.note {
                println!("           {}", yellow(n));
            }
        }
        if g.len() > 12 {
            println!("    {}", dim(&format!("… and {} more", g.len() - 12)));
        }
    }
    let unsub = items.iter().filter(|i| matches!(i.step, Step::OneClick(_) | Step::Mailto(_))).count();
    println!(
        "\n  {} senders · ~{} emails to archive (older mail beyond the scan window is included) · {} automatic unsubscribes",
        items.len(),
        total_msgs,
        unsub
    );
    if dry_run {
        println!("\n{} Nothing changed. Run without --dry-run to do it, or narrow with --auto-only / --sender / --exclude / --limit.", dim("[dry run]"));
        return Ok(());
    }
    if !yes {
        let ans = prompt(
            &format!("\nProceed with {} senders? Type {} and press Enter (Enter alone cancels)", items.len(), bold("yes")),
            None,
        )?;
        if !ans.trim().eq_ignore_ascii_case("yes") && !ans.trim().eq_ignore_ascii_case("y") {
            println!("Cancelled. Nothing changed. (You need to type: yes)");
            return Ok(());
        }
    }

    // ---- execute
    let pw = app_password(&email)?;
    let mut gmail = GmailImap::connect(&email, &pw).map_err(|e| anyhow::anyhow!(onboarding::explain_imap_error(&e).1))?;
    let transport = LiveTransport::new(&email, &pw)?;
    let run = store.start_run(id, "clean", false)?;
    let (mut archived, mut bytes, mut starred) = (0usize, 0u64, 0usize);
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    let mut pages = vec![];
    let mut errors = 0;
    for (i, it) in items.iter().enumerate() {
        let st = &it.sender.stats;
        print!("{:>4}/{} {} … ", i + 1, items.len(), truncate_chars(st.display_name.as_deref().unwrap_or(&st.address), 36));
        io::stdout().flush()?;
        match execute(it, run, id, store, &mut gmail, &transport) {
            Ok(r) => {
                archived += r.archived;
                bytes += r.archived_bytes;
                starred += r.skipped_starred;
                *counts.entry(r.outcome.clone()).or_default() += 1;
                let badge = match r.outcome.as_str() {
                    "unsubscribed" => green("unsubscribed"),
                    "requested" => green("unsubscribe email sent"),
                    "needs_user" => yellow("needs you (page)"),
                    "failed" => red("unsubscribe failed"),
                    "blocked" => dim("blocked"),
                    other => dim(other),
                };
                let extra = r.detail.as_deref().filter(|_| r.outcome == "failed").map(|d| format!(" ({})", truncate_chars(d, 80))).unwrap_or_default();
                println!("{badge}{} · archived {}{}", red(&extra), r.archived, if r.skipped_starred > 0 { format!(" · kept {} starred", r.skipped_starred) } else { String::new() });
                if let Some(u) = r.page_url {
                    pages.push((st.address.clone(), u));
                }
            }
            Err(e) => {
                errors += 1;
                println!("{}", red(&format!("error: {e:#}")));
                if errors >= 3 && errors == i + 1 {
                    store.finish_run(run, "aborted after 3 errors")?;
                    bail!("Stopping: the first {errors} senders all failed. Nothing else was changed.");
                }
            }
        }
    }
    gmail.logout();
    let summary = format!(
        "{} · archived {archived} emails ({}) · {errors} errors",
        counts.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", "),
        mb(bytes as i64)
    );
    store.finish_run(run, &summary)?;
    println!("\n{} {summary}", green("✓ Done:"));
    if starred > 0 {
        println!("  {}", dim(&format!("{starred} starred emails were left in the inbox.")));
    }
    if !pages.is_empty() {
        println!("\n{} these need one click from you on their website:", bold(&format!("{} unsubscribe pages", pages.len())));
        for (addr, url) in &pages {
            println!("  {}  {}", addr, dim(&truncate_chars(url, 90)));
        }
        if open_pages {
            for (_, url) in &pages {
                open_url(url);
            }
        } else {
            println!("  {}", dim("Re-run with --open-pages to open them, or copy the links."));
        }
    }
    println!("\nUndo anytime: {}   ·   Log: {}", bold(&format!("macsweep undo --run {run}")), bold("macsweep history"));
    Ok(())
}

fn undo(store: &Store, last: bool, run: Option<i64>, sender: Option<String>, yes: bool) -> Result<()> {
    let (email, id) = account(store)?;
    let filter = match (last, run, &sender) {
        (true, _, _) => format!("run_id={}", store.last_run_id(id, "clean")?.context("No clean runs yet.")?),
        (_, Some(r), _) => format!("run_id={r}"),
        (_, _, Some(p)) => {
            let ids: Vec<String> = store.find_senders(id, p)?.iter().map(|s| s.id.to_string()).collect();
            if ids.is_empty() {
                bail!("No sender matches \"{p}\".");
            }
            format!("sender_id IN ({})", ids.join(","))
        }
        _ => bail!("Say what to undo: --last, --run <id> or --sender <pattern>. See `macsweep history`."),
    };
    let actions: Vec<_> = store
        .actions(id, &format!("{filter} AND kind='archive' AND undone_at IS NULL"), 100_000)?;
    if actions.is_empty() {
        println!("Nothing to undo there.");
        return Ok(());
    }
    let n: i64 = actions.iter().map(|a| a.message_count).sum();
    println!("Will move {n} emails from {} senders back to the INBOX and mark those senders keep.", actions.len());
    println!("{}", dim("Unsubscribes can't be undone. Re-subscribe on the sender's site if needed."));
    if !yes && !confirm("Proceed?", true)? {
        return Ok(());
    }
    let pw = app_password(&email)?;
    let mut gmail = GmailImap::connect(&email, &pw).map_err(|e| anyhow::anyhow!(onboarding::explain_imap_error(&e).1))?;
    let rep = macsweep::clean::undo(store, &actions, &mut gmail)?;
    gmail.logout();
    println!("{} restored {}/{} emails for {} senders", green("✓"), rep.restored, rep.expected, rep.actions);
    if rep.restored < rep.expected {
        println!("  {}", dim("Some emails couldn't be found in All Mail (deleted elsewhere?)."));
    }
    println!("  {}", dim("Run `macsweep scan` to refresh the local index."));
    Ok(())
}

fn history(store: &Store, limit: usize) -> Result<()> {
    let (_, id) = account(store)?;
    let attempts = store.attempts(id, limit)?;
    let actions = store.actions(id, "1=1", limit)?;
    if attempts.is_empty() && actions.is_empty() {
        println!("No actions yet. Start with `macsweep clean --dry-run`.");
        return Ok(());
    }
    println!("{}", bold("Unsubscribe attempts (newest first)"));
    for a in &attempts {
        let outcome = match a.outcome.as_str() {
            "unsubscribed" | "requested" => green(&a.outcome),
            "failed" => red(&a.outcome),
            "needs_user" => yellow(&a.outcome),
            o => dim(o),
        };
        println!(
            "  run {:<3} {}  {:<10} {:<14} {}{}",
            a.run_id.unwrap_or(0),
            fmt_date(a.attempted_at),
            a.method,
            outcome,
            a.address.as_deref().unwrap_or("?"),
            a.http_status.map(|c| dim(&format!(" · HTTP {c}"))).unwrap_or_default()
        );
        if a.outcome == "failed" {
            if let Some(d) = &a.detail {
                println!("           {}", dim(&truncate_chars(d, 120)));
            }
        }
    }
    println!("\n{}", bold("Archive actions"));
    for a in &actions {
        let state = if a.undone_at.is_some() { yellow("undone") } else { green("archived") };
        println!(
            "  #{:<5} run {:<3} {}  {} {:>4} emails  {}",
            a.id,
            a.run_id.unwrap_or(0),
            fmt_date(a.created_at),
            state,
            a.message_count,
            a.address.as_deref().unwrap_or("?")
        );
    }
    Ok(())
}

fn decide(store: &Store, pattern: &str, decision: &str, yes: bool) -> Result<()> {
    let (_, id) = account(store)?;
    let value = match decision {
        "unsubscribe" | "block" | "keep" => Some(decision),
        "auto" | "clear" => None,
        other => bail!("Unknown decision \"{other}\". Use unsubscribe, block, keep or auto."),
    };
    let found = store.find_senders(id, pattern)?;
    if found.is_empty() {
        bail!("No sender matches \"{pattern}\".");
    }
    for s in found.iter().take(15) {
        let lock = if s.stats.never_touch { yellow(" 🔒") } else { String::new() };
        println!("  {:>5}  {} {}{}  now: {}", s.stats.msg_count, s.stats.display_name.as_deref().unwrap_or(""), dim(&format!("<{}>", s.stats.address)), lock, s.decision());
    }
    if found.len() > 15 {
        println!("  … and {} more", found.len() - 15);
    }
    if found.len() > 1 && !yes && !confirm(&format!("Apply \"{decision}\" to all {} senders?", found.len()), false)? {
        return Ok(());
    }
    if value.is_some() && value != Some("keep") && found.iter().any(|s| s.stats.never_touch) {
        println!("  {}", yellow("Note: this overrides a never-touch lock (receipts/OTP/you wrote to them)."));
    }
    for s in &found {
        store.set_user_decision(s.id, value)?;
        if value.is_some() && value != Some("keep") && s.status != "active" && s.status != "unsubscribed" {
            store.set_sender_status(s.id, "active", None)?;
        }
    }
    println!("{} {} sender(s) → {}", green("✓"), found.len(), value.unwrap_or("AI recommendation"));
    Ok(())
}

// ---------------------------------------------------------------------------------------
// ai

fn ai(store: &Store, cmd: AiCmd) -> Result<()> {
    match cmd {
        AiCmd::Show => {
            let cfg = AiConfig::load(store)?;
            println!("{}", bold("AI configuration"));
            let key_status = match (std::env::var("OPENROUTER_API_KEY").ok().filter(|v| !v.trim().is_empty()), secrets::openrouter_key()?) {
                (Some(k), _) => format!("{} (from OPENROUTER_API_KEY env)", onboarding::mask_key(&k)),
                (None, Some(k)) => format!("{} (macOS Keychain)", onboarding::mask_key(&k)),
                (None, None) => red("not set → run `macsweep ai key`"),
            };
            println!("  {:<22} {}", "openrouter_key", key_status);
            for f in aiconfig::FIELDS {
                let v = cfg.get(f.key);
                let tag = if cfg.is_default(f.key) { dim("default") } else { yellow("custom") };
                println!("  {:<22} {:<30} {}  {}", f.key, v, tag, dim(f.help));
            }
            println!("\n  {}", dim("Change: macsweep ai set <key> <value>   ·   Reset: macsweep ai reset [key]"));
            Ok(())
        }
        AiCmd::Set { key, value } => {
            let v = AiConfig::set(store, &key, &value)?;
            println!("{} {} = {v}", green("✓"), key.trim_start_matches("ai."));
            let cfg = AiConfig::load(store)?;
            if cfg.relevant_band_lo > cfg.relevant_band_hi {
                println!("  {}", yellow("Note: relevant_band_lo is above relevant_band_hi; they'll be swapped when used."));
            }
            if matches!(key.trim_start_matches("ai."), "jev_model" | "analyst_model") && v != "none" {
                println!("  {}", dim("Test it with `macsweep ai test`."));
            }
            Ok(())
        }
        AiCmd::Reset { key } => {
            AiConfig::reset(store, key.as_deref())?;
            println!("{} reset {}", green("✓"), key.as_deref().unwrap_or("all AI settings"));
            Ok(())
        }
        AiCmd::Key => {
            println!("{}", bold("OpenRouter key"));
            openrouter_setup(false)?;
            Ok(())
        }
        AiCmd::Models => {
            let key = openrouter_key()?;
            models_setup(store, &key)
        }
        AiCmd::Test => {
            let key = openrouter_key()?;
            let cfg = AiConfig::load(store)?;
            let mut ok = match onboarding::test_openrouter(&key) {
                Ok(info) => {
                    let r = check("key", Ok(format!("{} · {}", onboarding::mask_key(&key), info.summary())));
                    for w in onboarding::key_warnings(&info) {
                        println!("    {}", yellow(&format!("! {w}")));
                    }
                    r
                }
                Err(e) => check("key", Err(e)),
            };
            ok &= check(
                &format!("Jev ({})", cfg.jev_model),
                JevClient::new(&key, &cfg.jev_model).ping().map(|d| format!("{} answer(s), ${:.6}", d.answers.len(), d.cost)),
            );
            match &cfg.analyst_model {
                Some(a) => ok &= check(&format!("Analyst ({a})"), AnalystClient::new(&key, a).ping().map(|c| format!("ok, ${:.6}", c.cost))),
                None => println!("  {} Analyst: disabled", dim("–")),
            }
            if ok { Ok(()) } else { bail!("AI check failed. Fix with `macsweep ai key` or `macsweep ai models`.") }
        }
        AiCmd::Guide => {
            println!("{}", bold("Getting an OpenRouter API key for MacSweep"));
            openrouter_guide(false)?;
            println!("\n  Then run {} to paste and verify it.", bold("macsweep ai key"));
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------
// doctor / forget

fn check(label: &str, r: Result<String>) -> bool {
    match r {
        Ok(msg) => {
            println!("  {} {label}: {msg}", green("✓"));
            true
        }
        Err(e) => {
            println!("  {} {label}: {}", red("✗"), yellow(&format!("{e:#}")));
            false
        }
    }
}

fn doctor(store: &Store, db_path: &std::path::Path) -> Result<()> {
    println!("{}", bold("MacSweep doctor"));
    println!("  database: {}", db_path.display());
    let email = store.get_setting(keys::ACCOUNT_EMAIL)?;
    let mut ok = check("account", email.clone().context("not onboarded"));
    if let Some(email) = &email {
        let pw = secrets::gmail_app_password(email)?;
        ok &= check("Gmail App Password in Keychain", pw.as_ref().map(|_| "present".to_string()).context("missing"));
        if let Some(pw) = pw {
            ok &= check(
                "Gmail IMAP login",
                onboarding::test_gmail(email, &pw)
                    .map(|c| format!("{} emails in INBOX", c.inbox_count))
                    .map_err(|(_, m)| anyhow::anyhow!(m)),
            );
        }
    }
    let key = secrets::openrouter_key()?;
    ok &= check("OpenRouter key in Keychain", key.as_ref().map(|_| "present".to_string()).context("missing"));
    if let Some(key) = key {
        match onboarding::test_openrouter(&key) {
            Ok(info) => {
                ok &= check("OpenRouter key valid", Ok(format!("{} · {}", onboarding::mask_key(&key), info.summary())));
                for w in onboarding::key_warnings(&info) {
                    println!("    {}", yellow(&format!("! {w}")));
                }
            }
            Err(e) => ok &= check("OpenRouter key valid", Err(e)),
        }
        let cfg = AiConfig::load(store)?;
        let (jev, analyst) = (cfg.jev_model, cfg.analyst_model);
        ok &= check(&format!("Jev ({jev})"), JevClient::new(&key, &jev).ping().map(|d| format!("{} answer(s), ${:.6}", d.answers.len(), d.cost)));
        match analyst {
            Some(a) => ok &= check(&format!("Analyst ({a})"), AnalystClient::new(&key, &a).ping().map(|c| format!("ok, ${:.6}", c.cost))),
            None => println!("  {} Analyst: disabled", dim("–")),
        }
    }
    if ok {
        println!("\n{}", green("All good."));
        Ok(())
    } else {
        bail!("Some checks failed. Re-run `macsweep onboard` to fix them.")
    }
}

fn forget(store: &Store, yes: bool) -> Result<()> {
    if !yes && !confirm("Remove MacSweep's Gmail App Password and OpenRouter key from the Keychain?", false)? {
        return Ok(());
    }
    if let Some(email) = store.get_setting(keys::ACCOUNT_EMAIL)? {
        let removed = secrets::delete_gmail_app_password(&email)?;
        println!("Gmail App Password: {}", if removed { "removed" } else { "not found" });
        println!("  Also revoke it at {} so it stops working entirely.", onboarding::APP_PASSWORDS_URL);
    }
    let removed = secrets::delete_openrouter_key()?;
    println!("OpenRouter key: {}", if removed { "removed" } else { "not found" });
    Ok(())
}
