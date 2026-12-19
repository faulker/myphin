# Development

Build, test, debug tools, and project layout for Myphin.

[Back to README](../README.md)

## Build

```bash
scripts/build-macos.sh  # release Myphin.app in dist/, signed ad-hoc
```

The script wraps `dx bundle --desktop --release --package-types macos`. Plain `cargo build --release` and `cargo run` produce a binary without styles, because assets only load through `dx`. Use `dx serve --desktop` for day-to-day work.

## Test

```bash
cargo test
cargo test -- --ignored   # live tests: SimpleFIN demo token (network), local lmr-rs
```

## Debug tools

Setup → Debug adds two buttons to each row's editor in Activity: **Raw data** (the bank's original JSON for that transaction) and **AI trace** (the exact request and response for that payee). Both read from the ledger and send nothing.

## Project layout

- `src/providers`: `TransactionSource` trait, SimpleFIN, and the `Transport` HTTP abstraction
- `src/ai`: `Categorizer` trait, shared wire code, typesafe.ai, generic System One, and lmr-rs providers, the AI pass
- `src/sync`: windowed fetch, importer, dedup
- `src/store`: encrypted SQLite
- `src/domain`: categories, caps, rules, splits
- `src/ui`: Budget, Activity, Categories & Rules, Setup
- `assets`: `main.css` and the app icon (`icon.svg` source, `icon.png` for `cargo run`, `icon.icns` for bundles)
- `vendor/block`: patched copy of `block` 0.1.6 (pulled in by Dioxus via `cocoa`) that clears a future-Rust error; drop it once on Dioxus 0.8
- `simplefin.md`: SimpleFIN protocol notes
- `ui-spec.md`: screens and keys
- `ai.md`: AI categorization and adding a provider
- `screenshots`: images used in this README

Built with Rust and [Dioxus](https://dioxuslabs.com/). One crate, no npm.
