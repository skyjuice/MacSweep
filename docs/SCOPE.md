# MailJevUnsub — Scope (v0)

> Working name. Suite naming suggestion to match MacBar / MacMouse / MacKeys: **MacSweep**.

A native macOS utility, in the style of CCleaner, that **scans your mailbox, works out why each sender is still in your inbox, finds out whether and how you can unsubscribe, does the unsubscribe for you, and then cleans up what's left**. An LLM handles the judgment calls. Everything else is deterministic and stored locally in SQLite.

---

## 1. Problem & goal

- The inbox is full of sales, promo and "newsletter you never read" mail.
- Unsubscribing by hand means opening each email, finding the tiny link, clicking it, and sometimes getting through a landing page. It's slow, so it never gets done.
- **Goal:** one **Scan → Review → Clean** flow that:
  1. classifies every sender (relevant to me / not relevant / never touch),
  2. answers, for each one: *is there an unsubscribe? can it be clicked? what happens when it is?*
  3. unsubscribes, sweeps the old mail into Trash, and later checks that the sender actually stopped.

**Non-goals for v1:** being a full email client, replying or composing, server-side hosting, mobile.

---

## 2. What "can it be unsubscribed?" means technically

This is the core of the product. Each message is checked from the cheapest signal to the most expensive:

| # | Mechanism | Where it's found | How we "click" it | Reliability |
|---|-----------|------------------|-------------------|-------------|
| 1 | **One-click (RFC 8058)** | `List-Unsubscribe: <https://…>` + `List-Unsubscribe-Post: List-Unsubscribe=One-Click` | `POST` with body `List-Unsubscribe=One-Click`. No browser and no page. | ★★★★★. Gmail and Yahoo have required this from bulk senders since 2024, so most marketing mail has it. |
| 2 | **mailto (RFC 2369)** | `List-Unsubscribe: <mailto:unsub@…?subject=…>` | Send that email from your account over SMTP | ★★★★ |
| 3 | **HTTP link in header (no one-click)** | `List-Unsubscribe: <https://…>` only | Open in a hidden in-app WebView. Often lands on a "Confirm" page. | ★★★. Needs step 5. |
| 4 | **Link in the body** | An "unsubscribe / opt out / manage preferences" anchor in the HTML | Same as #3 | ★★. Needs step 5. |
| 5 | **Landing page agent** | Result of #3 / #4 | LLM reads the page's DOM or accessibility snapshot and decides: *already unsubscribed?* / *click "Unsubscribe all"* / *untick boxes + Save* / *needs login or captcha → give up and hand to the user* | ★★–★★★ |
| 6 | **Nothing available** | No header, no link | **Block rule**: future mail from that sender or domain goes straight to Trash, either as a Gmail filter or as a local rule applied on every scan | Always works |

**"What happened next?"** Every attempt is recorded with the method, the URL, the HTTP status, the final page text, a screenshot (for #3–5), the LLM's reasoning, and the outcome:
`unsubscribed` · `confirmation_pending` · `needs_user` (login/captcha) · `failed` · `blocked_instead`.

**Verification loop:** the sender is watched after the attempt. If it sends again after a grace period (default 3 days; US CAN-SPAM allows up to 10 business days), it's flagged **"Ignored your unsubscribe"** and the tool offers an auto-block rule.

### Safety rules (hard-coded, not up to the LLM)
- **Never** click links in mail that fails authentication. `Authentication-Results` must show DKIM or SPF `pass`, and the unsubscribe URL's domain must match the sender's domain or a known ESP (Mailchimp, SendGrid, Klaviyo, Braze, HubSpot, Salesforce MC, etc.). Suspicious mail is **blocked and trashed instead, never unsubscribed**, because clicking a link there confirms your address is live.
- Never type passwords, payment details or personal data into a landing page. If the page wants a login, the outcome is `needs_user`.
- **Never-touch classes:** transactional mail (receipts, OTP/2FA, bank, government, shipping), personal (people in your contacts or threads you've replied to), and anything you've starred. The LLM can't override these.
- **Dry-run is the default.** Nothing gets sent or clicked until you press **Clean**.
- Cleanup **moves mail to Trash only** (Gmail keeps Trash for 30 days), never expunges, and every action is listed in History with an **Undo** button.
- Rate limit: at most N unsubscribe requests per minute, with random jitter.

---

## 3. Where the AI is used: Jev via OpenRouter Decisions

**Model:** [`typesafe/jev-1.13`](https://openrouter.ai/typesafe/jev-1.13) on OpenRouter. Jev doesn't return free text; it returns typed answers to the questions you ask it. That suits this app well, because every judgment it makes is already a choice, a yes/no, or a score, and code can act on those directly with no prompt parsing.

- **Endpoint:** `POST https://openrouter.ai/api/alpha/decisions` with `Authorization: Bearer <OPENROUTER_API_KEY>`. The key is stored in the macOS Keychain.
- **Request shape:** `{ model, state, questions: { key: { type, instructions, criteria } }, session_id }`. One call can ask several questions about the same `state`.
- **Question types:**
  - `noul`: yes/no, returned as a 0–1 float plus `confidence`.
  - `choice`: picks one key from `criteria`, with `probabilities` and `confidence`.
  - `score`: places the answer on an ordered scale, returned as 0…N-1 with probabilities.
  - `box`: finds an element in an image. Docs list it for jev-1.14 only.
- **Cost:** about **$0.042 per million input tokens and $0 output**. Classifying ~600 senders at roughly 800 tokens each comes to **about $0.02 per full scan**.
- **Refusals:** a `refusal` answer or a missing key means **not answered**, and the sender stays **Keep**. A missing answer never counts as "safe to unsubscribe".
- **Endpoint status:** the API is **alpha** and the docs' examples use `jev-1.14`. The model slug lives in Settings, and the P0 spike checks which fields 1.13 actually accepts.

### Call 1: sender verdict (one call per sender, not per email)
`state` is the sender, domain, Gmail category, stats (count, read rate, last opened, replied, starred, in contacts) and 3–5 recent subjects with 300-character snippets.

```jsonc
"questions": {
  "category":  { "type": "choice", "instructions": "What kind of sender is this?",
                 "criteria": { "marketing": "Sales, promos, discounts, product pushes",
                               "newsletter": "Editorial / content digests",
                               "transactional": "Receipts, OTP, shipping, bank, bills, account security",
                               "social": "Notifications from social apps/communities",
                               "personal": "A real person or a thread the user takes part in",
                               "spam_suspect": "Unsolicited, deceptive or unknown origin" } },
  "relevant":  { "type": "noul", "instructions": "Does the user still get value from this sender, judging by engagement and content?" },
  "salesiness":{ "type": "score", "instructions": "How sales-driven is the content?",
                 "criteria": ["none", "occasional promo", "mostly promo", "pure sales blast"] }
}
```

**"Why is it still in my inbox?"** Jev doesn't write prose, so this sentence comes from a template filled with the stats and Jev's answers. For example: *"Marketing (96%) · 214 emails, 0 opened in 90 days · salesiness 2.8/3 · one-click available."* The output is the same every time and can be checked against the numbers.

### Call 2: landing-page agent (P2)
For each step, `state` is a trimmed version of the page's visible text plus a screenshot (`image_url`). The question is a `choice` whose criteria are built on the fly from the page's clickable elements (`el_3: "Button 'Unsubscribe from all'"`, `el_7: "Checkbox 'Weekly deals' (checked)"`), plus the fixed options `done_unsubscribed`, `needs_login_or_captcha` and `give_up`. The app runs at most 5 steps. A `noul` question, "Does this page confirm the user is unsubscribed?", sets the final outcome.

### Calls 3+: plain-English rules (P2)
A rule such as *"keep Grab ride receipts, kill Grab promos"* is turned into a `noul` question that runs on that sender's mail.

### Pairing: Jev decides, a cheap generative "analyst" model handles the harder cases
Both models go through **one OpenRouter key**. Jev runs on every sender because it's nearly free. The analyst, a cheap chat model whose slug is set in Settings (default `anthropic/claude-haiku-5.5`), is only called when a case needs more analysis or an action:

| Escalate to the analyst when… | The analyst does… |
|---|---|
| Jev refused a question or left one unanswered | Classifies the sender again and returns JSON with `{category, relevant, reason}` |
| Jev's top category probability is < 0.60, or the gap to the second choice is < 0.20 | Same as above, and its one-sentence `reason` is added to *why still here* |
| Jev's `relevant` score is between 0.35 and 0.65 | Same as above |
| A landing page needs reasoning beyond picking one element (P2) | Plans the next steps; Jev still makes the final pick |
| A plain-English rule needs to be compiled (P2) | Turns the rule into a structured rule |

The analyst is never used for safety gates. Those stay deterministic.

---

## 3b. Onboarding (Gmail app password, without sharing your real password)

The app never sees your Google password. It uses a **Gmail App Password**: a 16-letter code you create for MacSweep only and can revoke at any time. The wizard steps live in `src/onboarding.rs`, so the CLI and the GUI show the same text:

1. **Welcome + privacy:** what gets read, what goes to OpenRouter, and that the data lives in local SQLite.
2. **2-Step Verification:** Google requires it before you can create an app password. The **Open** button goes to `myaccount.google.com/signinoptions/twosv`.
3. **Create the app password:** **Open** goes to `myaccount.google.com/apppasswords`. Name it "MacSweep" and paste the 16 letters. Spaces are stripped automatically.
4. **Test the connection:** an IMAP login, read-only. Each failure gets a plain-language fix, e.g. *"wrong code"*, *"you pasted your normal password, use an app password"*, *"your Workspace admin disabled IMAP"*.
5. **OpenRouter (AI):** asks *"Do you already have an OpenRouter API key?"* If not, a 3-part guide opens each page in turn:
   1. **Create an account** at `openrouter.ai` (Sign up, with any sign-in method).
   2. **Add a little credit** at `openrouter.ai/settings/credits`. A full scan costs about $0.02 and $5 lasts a long time. OpenRouter charges a 5.5% fee ($0.80 minimum) and accepts cards, AliPay and USDC. Unused credit may expire after a year.
   3. **Create a key just for MacSweep** at `openrouter.ai/keys`: name it "MacSweep", **set a credit limit** (e.g. $2/month, which OpenRouter recommends), and copy the `sk-or-v1-…` key right away.

   The pasted key gets a format check (catches keys from other AI providers and truncated pastes), then a free `/api/v1/key` call. Warnings are shown for *no credit yet*, *no spend limit* and *limit almost used up*.
6. **Models:** Jev and analyst slugs, each tested with a one-token ping.
7. **Done:** all secrets are in the **macOS Keychain**, never in SQLite or files. The summary shows where to revoke each one.

### AI configuration (`macsweep ai`; Settings → AI in the GUI)
| Setting | Default | Meaning |
|---|---|---|
| `jev_model` | `typesafe/jev-1.13` | Jev slug that makes the typed decisions |
| `analyst_model` | `anthropic/claude-haiku-5.5` | Cheap chat model for escalations; `none` disables it |
| `escalate_min_prob` / `escalate_min_margin` | 0.60 / 0.20 | When Jev counts as "unsure" |
| `relevant_band_lo` / `_hi` | 0.35 / 0.65 | Undecided relevance zone, which also escalates |
| `max_cost_per_run` | $0.50 | Budget guard: a classify run stops at this spend |
| `auto_min_prob`, `auto_max_relevant`, `auto_min_salesiness`, `auto_min_messages`, `auto_unopened_days` | 0.90, 0.10, 2.0, 5, 90 | Level-2 auto-unsubscribe criteria (§4c) |

Commands: `ai show`, `ai set <k> <v>` (validated), `ai reset [k]`, `ai key` (guided add or replace of the key), `ai models` (re-pick and ping both models), `ai test`, `ai guide` (prints the sign-up guide). Settings live in SQLite (`ai.*`). The key lives only in the Keychain and is always displayed masked (`sk-or-v1-…abcd`).

---

## 4. UX: CCleaner flow in MacMouse's Liquid Glass

The UI copies **MacMouse** directly: the same Rust shell (`tao` window + `NSVisualEffectView` + `wry` WKWebView + `tray-icon`), and a single `index.html` reusing MacMouse's CSS tokens (`--ink`, `--accent`, `--card-bg`, `--seg-bg`, `--dot-live`, `--radius: 14px`, the Liquid and Frosted Glass themes, the Auto/Light/Dark setting and the glass opacity slider).

```
┌───────────────────────┬──────────────────────────────────────────────────────────────┐
│ ● ● ●                 │  Scan                                        [ Scan inbox ]  │
│ [✉] MacSweep          │  Find senders you no longer need.                            │
│  ● Gmail connected    │ ┌──────────────────────────────────────────────────────────┐ │
│                       │ │  12,480 emails · 612 senders · 3.1 GB                     │ │
│  ◎ Scan               │ │  ▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓░░░░░░░░  Analysing senders… 62%        │ │
│  ☰ Senders            │ └──────────────────────────────────────────────────────────┘ │
│  ⨯ Unsubscribe        │  RESULTS ● AI: Jev · OpenRouter                              │
│  🧹 Cleanup           │ ┌──────────────────────────────────────────────────────────┐ │
│  ⏱ History            │ │ ☑ Shopee        214  1-click ✓  0% read  Marketing  [›]  │ │
│  ⚖ Rules              │ │   "Promos only; you haven't opened one since March."      │ │
│  ─────────────        │ │ ☑ Medium Digest  98  mailto ✓   3% read  Newsletter [›]  │ │
│  ⚙ Settings           │ │ ☐ Maybank        41  —          🔒 Never touch (bank)    │ │
│                       │ │ ☑ RandomDeals   55  ⚠ unsafe → Block & trash        [›]  │ │
│ ┌ ACCOUNT ──── IMAP ┐ │ └──────────────────────────────────────────────────────────┘ │
│ │ Gmail (personal) ▾│ │      Selected: 41 senders · 2,310 emails · 640 MB           │
│ │ 612 senders       │ │                     [ Review ]   [ Clean selected ]         │
│ └───────────────────┘ │                                                              │
├───────────────────────┴──────────────────────────────────────────────────────────────┤
│ Last scan 2 min ago · Stored locally                     38 unsubscribed · 1.2 GB freed│
└──────────────────────────────────────────────────────────────────────────────────────┘
```

**Sidebar pages (mapped onto MacMouse's pattern):**
- **Scan**: the big CCleaner-style button, progress, a summary of the "junk found", and **Clean selected**.
- **Senders**: a sortable table (count, size, read rate, last opened, category, unsubscribe method). The detail drawer shows the *why still here* sentence, sample subjects, and the method found with a 🟢/🟡/🔴 badge for "can it be clicked".
- **Unsubscribe**: the live queue showing each attempt as it runs: method → HTTP status → landing-page screenshot → outcome. `needs_user` items get an **Open in browser** button.
- **Cleanup**: sweep options (Trash all from sender / keep last N / older than X days), with a preview count and size.
- **History**: every action with **Undo**. Also lists *"Ignored your unsubscribe"* offenders.
- **Rules**: allowlist, never-touch, auto-block, and plain-English rules.
- **Settings**: account, AI provider and privacy preview, safety limits, schedule, Menu Bar mode, Launch at Login, and glass and appearance (same as MacMouse).
- **Account card** in the bottom left, in the same slot as MacMouse's *Device* card.
- **Menu bar mode:** a weekly background scan with a notification: *"23 new promo senders found — Review"*.

---

## 4b. Cleanup options (what happens to old mail)

You choose in **Settings → Cleanup**. Each category has its own default, and any sender can be overridden in its detail drawer.

| Option | What it does in Gmail | Undo | Good for |
|--------|-----------------------|------|----------|
| **Archive** | Removes the `INBOX` label. Mail stays in All Mail and remains searchable. | Add `INBOX` back (always possible) | Newsletters, social, "might need it someday" |
| **Label + Archive** | Adds `MacSweep/<Category>` (e.g. `MacSweep/Promotions`) and archives | Remove the label and add `INBOX` back | Keeping it findable in one place |
| **Trash** | Moves to `[Gmail]/Trash`. Gmail deletes it permanently after 30 days. | Move back within 30 days | Pure promos and spam suspects, when you want the storage back |
| **Keep** | Nothing is moved. Only future mail is affected. | n/a | Senders you want gone in future but whose history you keep |

**Modifiers** that combine with any option: *keep the latest N* · *only mail older than X days* · *only unread*.

**Suggested defaults:** Marketing → **Trash** · Spam suspect → **Trash + block** · Newsletter → **Label + Archive** · Social → **Archive** · Transactional / Personal → **Keep, locked**.

Permanent deletion is **not offered in v1**.

---

## 4c. Automation levels and auto-unsubscribe criteria

**Settings → Automation**. The default is **Assisted**.

| Level | What it does |
|-------|--------------|
| **0 · Manual** | Scan and show results. Nothing is pre-ticked. |
| **1 · Assisted** (default) | Recommended senders are pre-ticked. You press **Clean**. |
| **2 · Auto, safe only** | The weekly menu-bar scan unsubscribes and cleans senders that pass **every** criterion below, then sends a summary notification with **Undo**. |
| **3 · Auto + agent** (P2, opt-in) | Same as level 2, but the landing-page agent also handles senders with a header or body link only. Results it isn't confident about go to `needs_user`. |

**A sender is auto-eligible (level 2) only if *all* of these are true:**
1. The unsubscribe method is **one-click (RFC 8058) or mailto**.
2. Safety is **safe**: DKIM or SPF `pass`, and the unsubscribe URL's domain matches the sender or a known ESP.
3. Jev returns `category = marketing` with probability **≥ 0.90**, `relevant` **≤ 0.10**, `salesiness` **≥ 2.0**, and no refusals.
4. The sender has sent **≥ 5 emails** and you've opened **0 in the last 90 days**.
5. You've **never** replied to them, starred their mail, or added them to Contacts. They aren't on the never-touch or allow lists, and you haven't marked them **Keep** before.
6. Not **first-time** auto: the sender must have shown up in at least one earlier scan that you reviewed.
7. The daily cap (default **20 senders**) hasn't been hit.

At level 2, auto-clean always uses **Archive**, the most reversible option, whatever the category default is. Trash happens only after manual review. Every threshold above can be changed in Settings.

---

## 5. Architecture

```
┌──────────── MacSweep.app (Rust, single binary ~5–8 MB) ─────────────┐
│ ui/ (wry WKWebView + index.html, MacMouse tokens)  ◄── JSON IPC ──► │
│ controller.rs  — commands: scan, classify, unsubscribe, sweep, undo │
│                                                                     │
│ mail/   imap.rs   (async-imap + rustls; Gmail X-GM-RAW / labels)    │
│         parse.rs  (mail-parser: headers, List-Unsubscribe, links)   │
│         smtp.rs   (lettre — mailto unsubscribes)                    │
│ unsub/  oneclick.rs (reqwest POST) · mailto.rs · agent.rs           │
│         agent.rs → hidden wry WebView + LLM step loop + screenshot  │
│ ai/     provider.rs (trait) · ollama.rs · apple_fm.rs · claude.rs   │
│ safety/ auth_results.rs · esp_allowlist.rs · never_touch.rs         │
│ store/  sqlite via rusqlite (bundled) + migrations                  │
│ macos/  keychain.rs (security-framework) · tray · autostart (reuse) │
└─────────────────────────────────────────────────────────────────────┘
Data:  ~/Library/Application Support/MacSweep/macsweep.sqlite
Secrets: macOS Keychain (IMAP app password / OAuth token / API keys)
```

**Mail access: Gmail first, other providers through a trait.** Everything sits behind a `MailProvider` trait (`list_since`, `fetch_headers`, `move_to`, `add_label`, `send`), so the core app never depends on Gmail:
- **v1: `GmailImap`.** IMAP with an app password. This works with Gmail (needs 2FA turned on), iCloud, Outlook and Yahoo. Gmail's IMAP extensions (`X-GM-RAW "category:promotions"`, `X-GM-LABELS`) also give us Gmail's own Promotions tab as a free signal. Scanning fetches **headers plus a small body slice only** (`BODY.PEEK[HEADER]`, `BODY.PEEK[TEXT]<0.4096>`). It's fast and never marks anything as read.
- **v2 (optional): `GmailApi`.** Gmail API with OAuth in a personal "testing" Google Cloud project. This adds real Gmail filters for block rules and faster batch modify.
- **Later: `GenericImap`.** iCloud, Outlook and Yahoo using the same code minus the Gmail extensions. Labels become folders, and the Promotions signal is dropped.

### SQLite schema (first cut)
```sql
accounts(id, provider, email, imap_host, created_at)
messages(id, account_id, uid, folder, message_id, from_addr, from_domain,
         subject, snippet, date, size_bytes, is_seen, is_flagged, replied,
         gmail_category, list_unsub_raw, list_unsub_post, body_unsub_url,
         auth_dkim, auth_spf, sender_id, scanned_at)
senders(id, account_id, address, domain, display_name,
        msg_count, unread_count, read_rate, total_bytes, first_seen, last_seen, last_opened,
        unsub_method,            -- oneclick|mailto|http|body_link|none
        safety,                  -- safe|suspect|never_touch
        category, category_prob, relevant, salesiness, jev_raw_json, why_still_here,
        model_used, classified_at,
        status)                  -- active|keep|queued|unsubscribed|blocked|ignored_unsub
unsub_attempts(id, sender_id, method, target, http_status, outcome,
               final_page_text, screenshot_path, llm_trace_json, attempted_at)
actions(id, kind, sender_id, message_count, bytes, undo_payload_json, created_at, undone_at)
rules(id, match_kind, pattern, action, source, created_at)   -- source: user|auto|nl
scans(id, started_at, finished_at, messages_seen, senders_new, errors)
settings(key, value)
```

---

## 6. Phased delivery

| Phase | Scope | Exit criteria |
|-------|-------|---------------|
| **P0: Spike (1–2 days)**: ✅ done; validated on a real inbox (~5k emails, Jev 1.13 ≈ $0.0001/sender) | CLI only: Gmail IMAP login → header scan → SQLite → print senders grouped with their unsubscribe method. Run Jev call 1 on 20 senders. | Real numbers on what % of your senders have one-click, mailto, links, or nothing. Confirmed which fields jev-1.13 accepts, the real cost per sender, and whether the verdicts look right. |
| **P1: MVP**: ✅ CLI + `MacSweep.app` (Overview, Senders, Clean, History, AI, Settings, onboarding) | MacMouse UI shell, Scan + Senders + Settings, LLM classification + *why still here*, **one-click + mailto** unsubscribe, archive to All Mail, History with Undo, Keychain | One full Scan → Clean cycle on a real inbox, nothing wrong touched |
| **P2: Agent** | Hidden-WebView landing-page agent with screenshots, verification loop ("ignored your unsubscribe"), auto-block rules, plain-English rules | ≥70% of `http` / `body_link` senders resolved without the user |
| **P3: Polish** | Menu-bar weekly scan + notifications, multi-account, Gmail API option, `.pkg`/`.dmg` + notarization (reuse MacMouse `scripts/`) | Installed in `/Applications`, Launch at Login |

---

## 7. Risks

| Risk | Mitigation |
|------|------------|
| Clicking unsubscribe on spam confirms the address is live | Auth + domain safety gate. Suspect senders get block-only. |
| LLM misclassifies a bank or OTP mail | A deterministic never-touch list runs **before** the LLM, plus dry-run, Trash-not-delete, and Undo |
| Landing pages that need login or captcha | `needs_user` outcome with a one-tap open in the browser. No automated workaround. |
| Big inbox (100k+) is slow | Incremental scan by UIDVALIDITY/UID. Headers only. Classify per sender, not per message. |
| Gmail app passwords need 2FA | Document it in onboarding. The Gmail API OAuth path comes in P3. |
| Overlap with Gmail's built-in "Manage subscriptions" | That covers header unsubscribes only. Our value is relevance judgment, body-link and landing-page handling, sweep plus verification, local history, and multi-provider support. |

---

## 8. Proposed stack (same as MacMouse wherever possible)

Rust 2021 · `tao` · `wry` · `tray-icon` · `objc2` (NSVisualEffectView, reusing MacMouse code) · `tokio` · `async-imap` + `rustls` · `mail-parser` · `lettre` · `reqwest` (also used for OpenRouter Decisions) · `rusqlite` (bundled) · `security-framework` (Keychain) · `serde`. Packaging reuses MacMouse `scripts/bundle_app.sh`, `install.sh` and `notarize.sh`.

---

## 9. Decisions

| # | Question | Decision |
|---|----------|----------|
| 1 | Model | **Jev** (`typesafe/jev-1.13`) through the OpenRouter Decisions API. The slug can be changed in Settings. |
| 2 | Mail provider | **Gmail first**, built on a `MailProvider` trait so other providers can be added |
| 3 | Cloud privacy | **OK.** Subjects, snippets and stats go to OpenRouter. Full bodies and attachments are never sent. |
| 4 | Cleanup | **User-selectable** per category (§4b). Defaults: Trash for marketing, Archive or Label for the rest. |
| 5 | Automation | **Levels 0–3** with strict criteria for auto-unsubscribe (§4c). The default is Assisted. |

| 6 | Name | **MacSweep** |
| 7 | Pairing | Jev + a cheap analyst model on the same OpenRouter key (§3) |
| 8 | Onboarding | Gmail App Password wizard; secrets in the Keychain (§3b) |
