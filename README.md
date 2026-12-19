<div align="center">

<img src="assets/icon.svg" alt="Myphin logo" width="96">

# Myphin

**A private, keyboard-friendly budget app that keeps your money data in a folder you own.**

![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey?style=flat-square)
![Built with](https://img.shields.io/badge/built%20with-Rust%20%2B%20Dioxus-orange?style=flat-square)
![License](https://img.shields.io/badge/license-MIT-blue?style=flat-square)

<img src="docs/images/hero.png" alt="Myphin budget screen" width="720">

</div>

## What it does

Myphin pulls in your bank transactions, helps you sort them into categories, and shows how each category is doing against a monthly cap. There is no account to sign up for and no cloud service. Everything lives in one encrypted file, in a folder you pick.

## Why use it

- 🔒 **Your data stays yours.** One encrypted ledger file. Keep it in iCloud Drive, Syncthing, or wherever you back up.
- 📊 **Real bank data.** Transactions sync through [SimpleFIN Bridge](https://bridge.simplefin.org/).
- ⌨️ **Fast to categorize.** Arrow through rows, type a few letters, press Enter.
- 🎯 **Rules and caps.** `*costco*` becomes Groceries, and monthly caps carry forward.
- 🧩 **Optional AI help.** It only sends the payee name and whether money went in or out.

## Install

Myphin is built from source. You need [Rust](https://rustup.rs/) 1.93 or newer and the Dioxus CLI.

```bash
cargo install dioxus-cli
git clone https://github.com/faulker/myphin.git
cd myphin
dx serve --desktop
```

<details>
<summary>Other install options</summary>

- macOS needs nothing else. Linux needs WebKitGTK. Windows needs WebView2.
- To make an app bundle on macOS, run `scripts/build-macos.sh`. It puts `Myphin.app` in `dist/`.

</details>

## Quick start

1. On first launch, pick an empty folder and choose a passphrase. Write it down, because it cannot be recovered.
2. Open Setup (the gear), paste a setup token from [SimpleFIN Bridge](https://bridge.simplefin.org/simplefin/create), and click Connect.
3. Add a few categories, then open Activity, pick the Uncategorized chip, and start typing.

More: [User guide](docs/GUIDE.md) · [AI categorization](docs/ai.md)

## Development

```bash
dx serve --desktop
cargo test
```

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) for builds, debug tools, and project layout.

---

<div align="center">
<sub>MIT License · Made by <a href="https://github.com/faulker">Winter Faulk</a> · <a href="https://github.com/faulker?tab=repositories">More projects</a></sub>
</div>
