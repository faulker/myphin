# User guide

A tour of Myphin, bank setup, AI categorization, shortcuts, and privacy.

[Back to README](../README.md)

## A quick tour

### Budget

See the month at a glance: total spent, income, and every category's progress toward its cap. Categories can nest one level (like `Food › Groceries`), and a parent rolls up its children's spending. Use `←` and `→` to move between months.

### Activity

Every transaction in one list. Filter by account, category, or month, or search by payee, notes, or amount. Chips at the top jump to what needs attention: Uncategorized rows, rows the AI sorted for you to review, and anything you've excluded.

![Activity screen listing transactions with their account and category](screenshots/activity.png)

### Categories and caps

Add categories, nest them, and set a monthly cap on each. A short description on each category helps the AI pick the right one. You can keep a category out of the budget entirely (it still gets tracked, it just doesn't count toward caps), or keep it off the list the AI sees.

![Categories & caps screen with descriptions, budget toggles, and cap amounts](screenshots/categories.png)

### Rules

A rule matches the bank's description with simple wildcards (`*` for anything, `?` for one character). It can set a category, or mark a row as a transfer, credit card payment, loan payment, income, or excluded. Payments and transfers never count as spending. You can also create a rule straight from a transaction in Activity.

![Rules screen with wildcard patterns and their actions](screenshots/rules.png)

### Setup

Connect banks, hide accounts you don't care about, pick a theme (Ledger, Ink, Paper, or Newsprint), configure AI, and change your passphrase.

![Setup screen showing a connected bank and its accounts](screenshots/setup.png)

## Getting started

### 1. Install the tools

- [Rust](https://rustup.rs/) 1.93 or newer
- [Dioxus CLI](https://dioxuslabs.com/learn/0.7/getting_started/): `cargo install dioxus-cli`
- macOS needs nothing else. Linux needs WebKitGTK (see the Dioxus desktop docs). Windows needs WebView2.

### 2. Run it

```bash
git clone <this-repo>
cd myphin
dx serve --desktop
```

### 3. Create your ledger

On first launch, pick an empty folder and choose a passphrase. Myphin creates an encrypted ledger there.

> **Write your passphrase down.** It's never stored anywhere, so there's no way to recover it if you forget.

### 4. Connect your bank

1. Get a setup token from [SimpleFIN Bridge](https://bridge.simplefin.org/simplefin/create). Want to try it first? Grab a demo token from the [developer page](https://beta-bridge.simplefin.org/info/developers).
2. In Myphin, open Setup (the gear, top right), paste the token, and click Connect.
3. Sync. Later you can re-sync any connection from the **Sync…** menu in the top bar.
4. Got a new card, or linked another account in SimpleFIN Bridge? Make a fresh setup token there and use **Update access** on the connection in Setup. Don't remove the connection: that deletes its history.

### 5. Start sorting

Go to Categories & Rules and add a few categories. Then head to Activity, pick the Uncategorized chip, and start typing. Add rules for anything that repeats.

## AI categorization (optional)

Myphin can send rows that no rule or remembered payee covers to an AI model. It picks a category using your category descriptions and only applies it when it's confident enough (70% by default, adjustable).

You have three options, all set up in Setup → AI:

- **[typesafe.ai](https://typesafe.ai)**, a hosted service. Paste your API key.
- **A model you run yourself** with [lmr-rs](https://github.com/faulker/lmr-rs), on this machine or elsewhere on your network. No API key needed. [openbmb/MiniCPM5-2B-GGUF](https://huggingface.co/openbmb/MiniCPM5-2B-GGUF) gives the best local results (`lmr-rs models download minicpm5-2b`, then `lmr-rs serve`). A Metal build (`--features metal`) is much faster than CPU on a Mac.
- **Any System One API.** Any server with a `/v1/systemone` endpoint, such as [Ollaya](https://ollaya.dev) running `winnow:e4b` or `laya:e4b`, or typesafe.ai itself with model `jev-latest`. Enter the server URL and model name; the key and certificate are optional.

Only the payee name and whether money went in or out are ever sent. Rows the AI categorized get an `ai` tag, and the AI chip in Activity lists them so you can double-check. To see exactly what goes over the wire, use "Debug a transaction" in Setup → AI.

Full details, including how to host a model and add a new provider, are in [`ai.md`](ai.md).

## Keyboard shortcuts

In Activity:

| Key | What it does |
| --- | --- |
| `↑` / `↓` | Move between rows |
| Type + `Enter` | Set the category (a unique prefix is enough) |
| `Space` | Select a row |
| `⌘E` | Exclude |
| `⌘⌫` twice | Delete |
| `/` | Jump to search |

On the Budget screen, `←` and `→` change the month. The full list is in [`ui-spec.md`](ui-spec.md).

## Privacy and security

- The ledger is encrypted with Argon2id and XChaCha20-Poly1305. Your passphrase is never saved.
- SimpleFIN access URLs and AI keys are stored inside the encrypted ledger and never written to logs.
- All connections use HTTPS. The one exception is a self-hosted model on your local network, which may use plain HTTP.
- While Myphin is open, a temporary unlocked copy (`.workspace.sqlite`) sits in the data folder. It's deleted when you quit. **Sync `ledger.enc`, not that file.**

### Changing your passphrase

Setup → Passphrase re-encrypts the ledger. Myphin keeps `ledger.enc.backup` under the old passphrase until you successfully unlock with the new one. If that unlock fails, quit, replace `ledger.enc` with `ledger.enc.backup`, and use the old passphrase.
