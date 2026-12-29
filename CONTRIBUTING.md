# Contributing to Pocketful CLI

Thanks for helping. Bug reports, fixes, docs and new features are all welcome.

## Before you start

- **Bugs:** open an issue with your OS, terminal, `pf --version`, the command you ran and what you expected. Run `pf doctor` and include its output. Remove tokens, client ids and account details first.
- **Features:** open an issue to discuss the idea before a large pull request, so the design can be agreed first.
- **Security problems:** do not open a public issue. See [SECURITY.md](SECURITY.md).

## Set up

You need Rust 1.85 or newer (edition 2024). TLS is rustls, so there is no OpenSSL to install.

```sh
git clone https://github.com/pocketful-tech/pocketful-cli
cd pocketful-cli
cargo build
cargo run -- --help
```

## Checks

Every pull request must pass:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`cargo test` needs no account and makes no network calls. Tests that use the live API are marked `#[ignore]`, only read data, and run only when you ask for them:

```sh
cargo test -- --ignored live_shots   # needs a signed-in session; see the test for its environment variables
```

## Rules for trading code

This tool can place real orders with real money, so these rules are strict:

1. **Never place, modify or cancel real orders while developing.** Use `--dry-run`, a read-only profile (`pf login --read-only`) and fakes in tests.
2. **Every write goes through the write gate** in `src/app.rs`: read-only refusal, `--dry-run`, the `Send? [y/N]` confirmation and `--yes` for scripts. In the terminal, writes go through `Cx::confirm`. Do not add a second path.
3. **Never retry a write.** A timeout must be reported as an unknown outcome.
4. **Never log or print tokens, passwords, MPINs or OTPs**, not even in debug output or test snapshots.
5. Test fixtures captured from the live API must have personal data removed: names, client ids, PAN, UPI and DP ids, application numbers.

## Project layout

| Path | What |
| --- | --- |
| `src/cli.rs` | Commands and flags (clap) |
| `src/app.rs` | Session, API client and the write gate |
| `src/cmd_*.rs` | One file per command group: auth, account, market, trade |
| `src/feed.rs` | WebSocket market feed |
| `src/config.rs` | Config folder, profiles and token storage |
| `src/tui/` | Full-screen terminal (ratatui) |
| `src/tui/core.rs` | `View`, `Modal`, the `Cx` context, background jobs and the feed hub |
| `src/tui/panes.rs` | Resizable panes (`Board`, `Split`) shared by every workspace |
| `src/tui/<workspace>.rs` | One module per workspace: overview, market, chart, chain, portfolio, orders, ipo |
| `docs/` | User guides |

To add a terminal workspace, add a `Ws` variant in `core.rs`, push its view in `make_views()` in `tui/mod.rs`, and build its layout on a `panes::Board`. Render it with `widgets::snapshot` in a test at 160x45 and 100x30.

## Style

- Formatting comes from `rustfmt.toml`. Run `cargo fmt`.
- Keep functions small and name things for what they do. Comment the reason, not the code.
- UI and docs text: plain English, short sentences, sentence case.
- Update the docs in `docs/` and the README when you change a command, flag, key or screen.
- Add an entry under **Unreleased** in [CHANGELOG.md](CHANGELOG.md).

## Pull requests

1. Fork the repository and create a branch from `production`.
2. Keep each pull request to one change, with tests.
3. Describe what changed and how you tested it. For terminal changes, add a screenshot or a text snapshot.

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
