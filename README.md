# MacSweep

A native macOS **Gmail cleaner** written in **Rust**, styled with Apple's **Liquid Glass** and **Frosted Glass** design languages. It works like CCleaner for your inbox:

1. **Scan** finds every sender in your inbox.
2. MacSweep explains **why each one is still there**.
3. It works out **whether and how you can unsubscribe**.
4. **Clean** unsubscribes and archives the old mail, and you can undo it.

MacSweep runs entirely on your Mac. It talks to Gmail over IMAP using a revocable **App Password** (never your Google password), stores everything in local **SQLite**, keeps secrets in the **macOS Keychain**, and uses the AI only to classify senders. It never uses the AI for safety decisions.

> **Part of the Mac Utility Suite by [`skyjuice`](https://github.com/skyjuice):** the same native shell as **[MacMouse](https://github.com/skyjuice/MacMouse)** and **[MacBar](https://github.com/skyjuice/MacBar)**.

---

## Screenshots

<p align="center">
  <strong>Overview: scan ring, inbox health and recommendations (Dark Liquid Glass)</strong><br/><br/>
  <img src="docs/screenshots/overview-dark.png" alt="MacSweep Overview in Dark Liquid Glass" width="840" />
</p>

| Senders: why it's still here (Light) | Clean plan (Frosted Glass) | Onboarding: Gmail App Password |
| :---: | :---: | :---: |
| <img src="docs/screenshots/senders-light.png" alt="MacSweep Senders list with per-sender decisions" width="290" /> | <img src="docs/screenshots/clean-frosted-dark.png" alt="MacSweep Clean plan grouped by unsubscribe method" width="290" /> | <img src="docs/screenshots/onboarding-light.png" alt="MacSweep onboarding sheet for Gmail App Password" width="290" /> |

<sub>Screenshots use fictional demo data.</sub>

---

## What it does

- **Read-only scan.** MacSweep opens your inbox with `EXAMINE` and fetches with `BODY.PEEK`, so nothing is marked read, moved or clicked. It reads the headers of up to N recent emails, samples one body per sender, and picks up Gmail's Promotions / Social / Updates tabs.
- **Can it be unsubscribed?** For every sender MacSweep detects, from cheapest to most involved:

  | Method | Source | How MacSweep acts |
  |---|---|---|
  | **One-click** | `List-Unsubscribe` + `List-Unsubscribe-Post: List-Unsubscribe=One-Click` ([RFC 8058](https://www.rfc-editor.org/rfc/rfc8058)) | A single HTTPS `POST`, no browser |
  | **Email** | `List-Unsubscribe: <mailto:…>` ([RFC 2369](https://www.rfc-editor.org/rfc/rfc2369)) | Sends the unsubscribe email from your Gmail (SMTP, same App Password) |
  | **Page** | An http(s) header link, or an "unsubscribe" link in the body | Opens it for you to finish (an AI page agent is planned) |
  | **None** | Nothing found | **Block**: archive now, and archive new mail on every clean |
- **Why is it still here?** Each sender gets one line, built from real stats (emails, how many you opened, last opened, Gmail tab) plus the AI verdict.
- **Safety is deterministic.** These checks are code, never AI:
  - Links are only clicked for mail that passes **DKIM or SPF**, and only over **HTTPS**.
  - Suspect senders are archived, never clicked.
  - **Never-touch locks**: people you wrote to, replied to or starred, plus receipts, OTPs and banks.
- **Clean = Archive.** Mail leaves the Inbox but stays in **All Mail**. Nothing is deleted, starred mail is never moved, and every action is logged with Message-IDs so **Undo** can put it back.
- **Follow-up.** New mail from senders you've handled is swept automatically. A sender that keeps mailing more than 3 days after unsubscribing is flagged as *ignored your unsubscribe* and blocked.

## AI: Jev + a cheap analyst

MacSweep uses [OpenRouter](https://openrouter.ai) with one key:

- **[Jev](https://openrouter.ai/typesafe/jev-1.13)** (OpenRouter Decisions API) returns **typed** answers, not prose. For each sender it gives a `choice` (category), a `noul` (is this still useful to you?) and a `score` (how sales-heavy). That costs about **$0.0001 per sender**, or around $0.02–0.05 for a full inbox.
- **Analyst:** a cheap chat model (configurable, default `anthropic/claude-haiku-5.5`) is only called when Jev is unsure: it refused, its confidence was low, the top two categories were close, or relevance was undecided.
- Only the **sender, subject lines and a 300-character preview** are sent. Full emails and attachments never leave your Mac.
- There's a **budget guard** (default $0.50 per run), an analyst circuit breaker, and every threshold can be configured.

## Automation criteria

A sender is **auto-eligible** only when *all* of these are true:
- One-click or email unsubscribe is available.
- The sender authenticates, and the link is HTTPS.
- Jev says `marketing` with at least 90% confidence, usefulness is at most 0.10, and salesiness is at least 2.
- At least 5 emails, and none opened in 90 days.
- You've never replied, starred, or emailed them.
- No lock applies.

Everything else waits for you to review it.

---

## Requirements

- **macOS 13 Ventura or newer**, Apple Silicon (prebuilt release) or build from source
- A **Gmail** account with **2-Step Verification** (required by Google for App Passwords)
- An **OpenRouter** account and API key, needed only for AI classification. The setup sheet walks you through creating one.

## Installation

### Option 1: Download a release

1. Download `MacSweep-v*-arm64.dmg` from **[Releases](https://github.com/skyjuice/MacSweep/releases/latest)**.
2. Open it and drag **MacSweep** into **Applications**.
3. Builds are signed with a Developer ID. If a build isn't notarized yet, macOS blocks the first launch. Either right-click MacSweep → **Open** → **Open** (or System Settings → Privacy & Security → **Open Anyway**), or run this once:
   ```bash
   xattr -dr com.apple.quarantine /Applications/MacSweep.app
   ```

### Option 2: Build from source

```bash
git clone https://github.com/skyjuice/MacSweep.git
cd MacSweep
./scripts/install.sh
```

You need the Rust toolchain (`curl https://sh.rustup.rs -sSf | sh`) and the Xcode Command Line Tools. The script builds a release binary, renders the app icon, bundles and signs `MacSweep.app`, installs it to `/Applications` and opens it.

### First launch

1. **Gmail:** turn on 2-Step Verification, create an **App Password** named "MacSweep" at [myaccount.google.com/apppasswords](https://myaccount.google.com/apppasswords), and paste the 16 letters. MacSweep tests a read-only login before saving it.
2. **OpenRouter:** paste your key, or choose *I need an account* for a 3-step guide (sign up → add a little credit → create a key with a spend limit).
3. When macOS asks whether MacSweep may use its Keychain items, click **Always Allow**.
4. **Scan → Classify → Clean.**

To revoke access at any time, delete the App Password on Google and the key on OpenRouter. *Settings → Forget* removes both from the Keychain.

---

## Command line

The same engine is available as a CLI:

```bash
macsweep onboard                      # guided setup (App Password + OpenRouter key → Keychain)
macsweep scan [--days 365 --max 5000] # read-only scan
macsweep report                       # unsubscribe methods, safety, verdicts
macsweep classify --limit 600         # Jev (+ analyst when unsure), budget-guarded
macsweep senders --sort unread        # per-sender method, safety, recommendation, "why"
macsweep decide <pattern> <unsubscribe|block|keep|auto>
macsweep clean --dry-run              # the plan; changes nothing
macsweep clean [--auto-only] [--sender X] [--exclude Y] [--limit N] [--open-pages]
macsweep history                      # every unsubscribe attempt and archive action
macsweep undo --last | --run N | --sender X
macsweep ai [show|set|reset|key|models|test|guide]
macsweep doctor                       # Keychain, Gmail login, key, both models
```

Inside the app bundle the binary is at `/Applications/MacSweep.app/Contents/MacOS/macsweep`. Running it with no command opens the app.

## How it's built

| Layer | Crates / frameworks |
|---|---|
| Window | `tao` + `wry` (WKWebView) + `NSVisualEffectView` via `objc2`, the same shell and design tokens as MacMouse |
| Mail | `imap` (Gmail over TLS), `mail-parser`, `lettre` (SMTP for mailto unsubscribes) |
| AI | `reqwest` → OpenRouter Decisions (Jev) and chat completions (analyst) |
| Storage | `rusqlite` (bundled SQLite) at `~/Library/Application Support/MacSweep/`, `security-framework` (Keychain) |

The full design, covering safety rules, the AI pairing, automation levels and the roadmap, is in **[docs/SCOPE.md](docs/SCOPE.md)**.

## Privacy

- Your mail stays on Gmail. MacSweep stores metadata only (sender, subject, date, flags, unsubscribe headers, a 300-character preview per sender) in local SQLite.
- Secrets live in the macOS Keychain only.
- Sent to OpenRouter: sender, recent subject lines, a short preview and stats, for classification only. Run `macsweep classify --show-state` to see exactly what is sent.
- There's no telemetry and no server.

## Development

```bash
cargo test                      # unit tests, fake-mailbox scan, mock OpenRouter, clean/undo flow, GUI bridge
cargo run -- --help             # CLI
cargo run                       # app window
./scripts/build_dmg.sh          # signed DMG
./scripts/notarize.sh           # notarized DMG (needs: xcrun notarytool store-credentials MacSuiteNotary)
```

Without the Rust backend (no `window.ipc`), the UI falls back to built-in demo data, which is handy for previewing UI changes in a browser.

## Roadmap

- Menu-bar mode with a weekly background scan and notifications
- An AI page agent to finish "unsubscribe page" links (in a sandboxed WebView, with screenshots in History)
- Gmail API option (real filters), plus iCloud / Outlook over generic IMAP

## License

[MIT](LICENSE)
