# MacSweep

A native macOS mailbox cleaner, part of the skyjuice Mac Utility Suite (MacBar · MacMouse · MacSweep).
It finds the sales and promo senders cluttering Gmail, explains **why each one is still in your inbox**,
works out **whether and how you can unsubscribe**, and (from P1) unsubscribes and sweeps old mail.

- **No OpenRouter account?** Onboarding (or `macsweep ai key`) walks you through sign-up, adding ~$5 credit, and
  creating a spend-limited key just for MacSweep.
- **AI:** [Jev](https://openrouter.ai/typesafe/jev-1.13) (typed decisions, ~$0.02 per full scan), paired with a cheap
  analyst model that is only called when Jev is unsure. Both use one OpenRouter key.
- **Gmail access:** an **App Password** (16 letters, MacSweep-only, revocable). Your Google password is never used.
- **Storage:** local SQLite in `~/Library/Application Support/MacSweep/`. Secrets live in the **macOS Keychain**.
- **Scan is read-only** (`EXAMINE` + `BODY.PEEK`). Only `clean` changes anything: it unsubscribes (RFC 8058 one-click POST, or an email via Gmail SMTP) and **archives** mail (moves it from INBOX to All Mail; never deletes it, never moves starred mail). Every action is logged and `undo` can reverse it.

Full scope, UX and roadmap: [`docs/SCOPE.md`](docs/SCOPE.md).

## Install the app

**From a release (Apple Silicon):** download `MacSweep-v*-arm64.dmg` from
[Releases](../../releases), open it and drag **MacSweep** to **Applications**.
Builds are signed with a Developer ID. If a build isn't notarized yet, macOS blocks the first launch:
right-click MacSweep → **Open** → **Open** (or System Settings → Privacy & Security → **Open Anyway**), or run
`xattr -dr com.apple.quarantine /Applications/MacSweep.app` once.

**From source** (needs Rust: `curl https://sh.rustup.rs -sSf | sh`):

```bash
./scripts/install.sh
```

This builds `MacSweep.app` (Liquid Glass UI, same shell as MacMouse), installs it to `/Applications` and opens it.
On first launch, macOS asks whether MacSweep can use its Keychain items: click **Always Allow**.
On a new Mac the setup sheet walks you through the Gmail App Password and the OpenRouter key; both stay in that
Mac's Keychain. Scan data is per-Mac (local SQLite), so run a scan there first.
The app and the CLI share the same local database, so an existing scan shows up immediately.

Sections: **Overview** (scan ring, health tiles, recommendations) · **Senders** (search, filters, per-sender
Unsubscribe / Block / Keep) · **Clean** (plan with checkboxes, live log, undo) · **History** (runs + attempts, undo)
· **AI** (key, test, classify, models & thresholds) · **Settings** (glass style, appearance, account, data).

## CLI quick start

```bash
cargo build --release
./target/release/macsweep onboard              # guided: 2-Step → App Password → test → OpenRouter key → models
./target/release/macsweep scan                 # last 365 days, newest 5000 INBOX emails (--days / --max)
./target/release/macsweep report               # % of senders per unsubscribe method, safety, locks
./target/release/macsweep classify --limit 20  # Jev verdicts (+ analyst when unsure); add --show-state to see what's sent
./target/release/macsweep senders --limit 40   # per-sender: method, safety, recommendation, "why still here"
./target/release/macsweep clean --dry-run      # the plan: what gets unsubscribed/archived, changes nothing
./target/release/macsweep clean --limit 1      # do it for one sender first; then --auto-only; then everything
./target/release/macsweep decide grab keep     # override: unsubscribe | block | keep | auto
./target/release/macsweep history              # every unsubscribe attempt and archive action
./target/release/macsweep undo --last          # put archived mail back (sender becomes keep)
./target/release/macsweep ai                   # AI config: models, thresholds, budget, key status
./target/release/macsweep ai guide             # how to create an OpenRouter account + key
./target/release/macsweep ai key               # guided: add/replace the OpenRouter key
./target/release/macsweep ai set analyst_model none   # e.g. Jev only; `ai reset` to undo
./target/release/macsweep doctor               # check Keychain, Gmail login, key, both models
./target/release/macsweep forget               # remove secrets from Keychain
```

Optional: `cargo install --path .` to put `macsweep` on your PATH.

## What the scan answers per sender

| Question | Source |
|---|---|
| Is there an unsubscribe button? | `List-Unsubscribe` header (RFC 2369) or an "unsubscribe" link in the latest email body |
| Can it be clicked automatically? | **one-click** (RFC 8058 POST) or **mailto** = yes. Header/body page link = needs the page agent (P2). None = block rule. |
| Is it safe to click? | DKIM/SPF pass, and the link is on the sender's own domain or a known ESP. Otherwise **block only**. |
| Should it be touched at all? | Never-touch locks: you emailed, replied to or starred the sender; receipts/OTP/bank; Jev says transactional or personal |
| Why is it still here? | Stats + Jev's typed answers, rendered as one sentence (+ the analyst's reason when escalated) |

## Development

```bash
cargo test                      # unit + fake-mailbox scan + mock-OpenRouter tests (offline)
cargo run --example probe       # live check with bogus creds: Gmail TLS + error mapping, OpenRouter reachability
```
