# Changelog

All notable changes to Pocketful CLI are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.2] - 2026-12-30

### Added

- `L` (Shift-L) in the terminal signs out, after asking. When signed out it opens the sign-in screen.

### Fixed

- The terminal now opens the sign-in screen as soon as the server rejects the saved session, instead of showing "auth failed" in every pane.
- QR sign-in: when the server rejects the scanned token, `pf` retries without the device id and after a short wait, then tries the profile endpoint. If the token is still rejected, the error points to `qr-debug.json` in the config folder: a report with field names and server answers only, no secrets.

## [0.1.1] - 2026-12-29

### Added

- The installers offer to sign in at the end and open the terminal. Set `PF_NO_LAUNCH=1` to skip.
- New sign-in screen: a QR code on the left that loads and refreshes by itself, and password or email code plus MPIN on the right. Whichever finishes first signs in. `Ctrl-R` ticks read-only and `Ctrl-N` gets a new QR code.

### Fixed

- Windows installer: an error closed the PowerShell window instead of showing the message. Downloads now work on Windows PowerShell 5.1 everywhere.

## [0.1.0] - 2026-12-29

First public release.

### Command line

- Sign in with password and MPIN, QR code or OTP. `--read-only` profiles refuse every write.
- Profile, funds, holdings, positions, orders, trades and GTT.
- Quotes, LTP, market depth, instrument search, option chains with greeks, and history as a table, JSON or CSV.
- Live streams of ticks and order updates as NDJSON, and `pf watch` for a live ticker.
- Place, modify, cancel and exit orders, including AMO, bracket, cover, iceberg and GTT orders. Every write goes through one gate: `--dry-run`, a `Send? [y/N]` prompt, `--yes` for scripts, `confirm-above` limits, and no retries.
- `pf alerts` lists price alerts. `pf ipo` lists IPOs and your applications.
- `--json` on every command, stable exit codes, and `pf doctor` for connectivity checks.

### Terminal

- Full-screen terminal (`pf` or `pf tui`) with seven workspaces: Overview, Market, Chart, Option chain, Portfolio, Orders and IPO.
- Resizable panes in every workspace. `Tab` or a click focuses a pane, `z` zooms it, and `=` or a mouse drag resizes it. Sizes are remembered.
- Live WebSocket prices, charts with indicators and older-history loading, and option chains with live IV and delta.
- The header shows feed state (live, idle, connecting, offline), NSE market status, available funds and the account.
- Order ticket, instrument and command search, help, and six themes (Photon by default; `t` to choose).

### Distribution

- Single binaries for Windows, Linux (static musl) and macOS, on x64 and ARM64.
- One-line installers that check SHA-256 hashes.

[Unreleased]: https://github.com/pocketful-tech/pocketful-cli/compare/pf-v0.1.2...HEAD
[0.1.2]: https://github.com/pocketful-tech/pocketful-cli/compare/pf-v0.1.1...pf-v0.1.2
[0.1.1]: https://github.com/pocketful-tech/pocketful-cli/compare/pf-v0.1.0...pf-v0.1.1
[0.1.0]: https://github.com/pocketful-tech/pocketful-cli/releases/tag/pf-v0.1.0
