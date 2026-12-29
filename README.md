# pf: Pocketful from the terminal

A single small binary (a few MB, no runtime) for Pocketful. It is a command-line client **and** a full-screen trading terminal: login, portfolio, orders, GTT, option chains, charts, history and live streams.

```
pf login                       # password + MPIN (or --qr, --otp)
pf                             # full-screen terminal: market, chart, option chain, portfolio, orders
pf summary                     # funds, holdings, positions, working orders
pf buy RELIANCE 10             # market CNC; shows LTP, margin, charges, then asks
pf sell INFY 5 -p 1890 --mis   # limit intraday
pf chain NIFTY --greeks        # option chain with live IV / delta / OI
pf watch NIFTY BANKNIFTY RELIANCE
```

![The pf terminal: Market, Chart, Option chain and Portfolio](docs/assets/screens-1.png)

## Documentation

| Guide | What is in it |
| --- | --- |
| [Getting started](docs/getting-started.md) | Install, sign in (password + MPIN, OTP, QR, headless, read-only), first commands |
| [Terminal guide](docs/terminal.md) | The full-screen terminal: every screen and key, order ticket, search, themes, mouse |
| [CLI reference](docs/cli-reference.md) | Every command and flag, symbol syntax, intervals |
| [Orders and safety](docs/orders-and-safety.md) | The write gate, `--dry-run`, `--yes`, `confirm-above`, read-only, AMO, pre-trade checks |
| [Scripting](docs/scripting.md) | `--json`, exit codes, NDJSON, CSV, jq and PowerShell examples, environment variables, AI agents |
| [Configuration](docs/configuration.md) | Config folder, profiles, settings, token storage, cache, themes |
| [Troubleshooting](docs/troubleshooting.md) | Session errors, read-only refusals, unknown outcomes, colours and fonts, Windows and Linux notes |
| [Releasing](docs/releasing.md) | One-click release, installers, local builds (maintainers) |
| [SKILL.md](SKILL.md) | Short guide for AI agents that call `pf` |

## Install

Pre-built binaries (Windows x64/ARM64, Linux x64/ARM64 static musl, macOS universal) are attached to each `pf-v*` release together with `SHA256SUMS`. The installers verify the checksum and refuse to install on a mismatch.

```
# Linux / macOS
curl -fsSL https://raw.githubusercontent.com/pocketful-tech/pocketful-cli/production/scripts/install.sh | sh

# Windows (PowerShell)
irm https://raw.githubusercontent.com/pocketful-tech/pocketful-cli/production/scripts/install.ps1 | iex
```

Options (environment variables): `PF_VERSION` (default: latest), `PF_INSTALL_DIR` (default `~/.local/bin` or `%LOCALAPPDATA%\pf\bin`), `PF_REPO`, and `GITHUB_TOKEN` when the repository is private (the one-liners above need a public repo; otherwise download `scripts/install.sh` / `install.ps1` with `gh` or a clone and run them with the token set; see [Releasing](docs/releasing.md#private-repository)).

**Manual download.** Get `pf-<version>-<target>.tar.gz` (or `.zip` on Windows) and `SHA256SUMS` from the release page, then verify before unpacking:

```
sha256sum -c --ignore-missing SHA256SUMS            # Linux
shasum -a 256 -c --ignore-missing SHA256SUMS        # macOS
(Get-FileHash pf-<version>-<target>.zip).Hash       # Windows; compare with the line in SHA256SUMS
```

Targets: `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-apple-darwin`, `aarch64-apple-darwin`, `universal-apple-darwin`. Put `pf` (or `pf.exe`) anywhere on your `PATH`.

## Run

```
pf login      # sign in once (password + MPIN, or --qr / --otp)
pf            # no arguments: full-screen terminal when attached to a terminal
pf tui        # the full-screen terminal explicitly
pf summary    # funds, holdings, positions, working orders
pf doctor     # check connectivity, session and live feed
```

In the terminal: `1`-`5` switch screens, `/` searches, `b` / `s` trade, `T` picks a theme, `?` shows the keys of the current screen, `q` quits. See the [Terminal guide](docs/terminal.md).

## Commands at a glance

| Area | Commands |
| --- | --- |
| Account | `login`, `logout`, `whoami`, `profile`, `funds`, `holdings`, `positions`, `summary` |
| Orders | `orders`, `order ID`, `trades`, `buy`, `sell`, `margin`, `modify`, `cancel`, `exit`, `convert`, `gtt` |
| Market | `search`, `instrument`, `ltp`, `quote`, `depth`, `history`, `chain`, `market` |
| Live | `watch`, `stream ticks`, `stream orders`, `positions --live`, `chain --watch` |
| Lists | `watchlist` (`wl`) |
| Tools | `tui`, `api`, `doctor`, `config`, `completion` |

**Symbols**: `RELIANCE` (NSE first, then BSE), `BSE:TCS`, `NIFTY` / `BANKNIFTY` / `SENSEX` / `INDIAVIX` (indices), `NFO:NIFTY26JAN24000CE`, `MCX:CRUDEOIL`, and `NSE:#2885` (by token). Full list of commands and flags: [CLI reference](docs/cli-reference.md).

```
pf buy RELIANCE 10 -p 2500                 # limit
pf sell RELIANCE 10 -p 2448 -t 2450        # SL (limit + trigger)
pf buy SBIN 100 -p 800 --sl 790 --target 820   # bracket order
pf buy RELIANCE 10 -p 2500 --wait          # follow until filled / rejected
pf history NIFTY -i 1d --days 365 --csv > nifty.csv
```

## Safety model for writes

Every write (orders, modify, cancel, exit, convert, GTT, watchlist edits, non-read `pf api` calls) goes through one gate:

1. **Read-only** profiles, and `POCKETFUL_READONLY=1`, refuse every write.
2. `--dry-run` prints the exact HTTP request (method, URL, JSON body) and sends nothing.
3. On a terminal you are asked `Send? [y/N]`; the default is No.
4. Without a terminal (scripts, agents), a write needs `--yes`. Otherwise it fails with `ConfirmationRequired` and sends nothing.
5. `pf config set confirm-above 200000`: orders worth more than this always ask on a terminal, even with `--yes`, and are refused when no terminal is attached.
6. Writes are never retried. A timeout or 5xx on a write is reported as `OutcomeUnknown` (`"outcome":"unknown"` in JSON), so you check `pf orders` instead of placing it twice.

Details: [Orders and safety](docs/orders-and-safety.md). When the exchange is closed, regular orders go to the AMO endpoint automatically.

## Scripting

- `--json` puts machine-readable data on stdout. Errors become `{"ok":false,"error":{"type","message","hint","code"}}`.
- Live commands with `--json` (`watch`, `stream`, `positions --live`, `chain --watch`) emit NDJSON, one object per line.
- stdout carries only data. Notices, hints, warnings and prompts go to stderr.
- Exit codes: `0` ok, `1` failure, `2` usage or validation error, `130` cancelled.

```
pf --json holdings | jq '.totals'
pf stream orders | jq -c 'select(.data.state=="rejected")'
pf --json -y buy RELIANCE 1 -p 2400 || echo "not placed"
```

Environment variables (`POCKETFUL_PROFILE`, `POCKETFUL_TOKEN` + `POCKETFUL_CLIENT_ID`, `POCKETFUL_READONLY`, `POCKETFUL_CONFIG_DIR`, `POCKETFUL_THEME`, `NO_COLOR`, ...) are listed in [Scripting](docs/scripting.md#environment-variables).

## Security

- **Session tokens** live in the Windows Credential Manager or the macOS Keychain. On Linux, or when the store is unavailable, they go into `config.json`, which is written atomically with mode `0600` in a `0700` directory.
- **Passwords, OTPs and MPINs are never stored or logged.** Prompts read from the terminal with echo off.
- **Only HTTPS and WSS** are used. TLS is rustls with the Mozilla root store. `pf api` accepts paths only, so a token is never sent to another host.
- `--debug` traces redact `token=` query values. The Authorization header is never printed.
- The release build uses `panic = "abort"` and stripped symbols. It has no telemetry.

## Build from source

```
cargo build --release          # target/release/pf(.exe)
cargo test
scripts/build-local.sh         # or scripts\build-local.ps1 on Windows
```

`build-local` builds every target this machine can, into `dist/<version>/` as archives plus `SHA256SUMS`: the host target, and `x86_64-unknown-linux-musl` inside a `rust:alpine` container when Docker is running.

Rust 1.85+ (edition 2024). TLS is rustls with the `ring` provider, so there is no OpenSSL and no C toolchain beyond what `ring` needs. On Windows without Visual Studio, use the GNU toolchain: `rustup override set stable-x86_64-pc-windows-gnu` (`build-local.ps1` picks it automatically when there is no MSVC linker).

## Release (maintainers)

One click: GitHub > Actions > `pf-release` > Run workflow. Leave `version` empty to use the version in `Cargo.toml`. The workflow tests, builds all targets (MSVC on Windows runners, `cargo-zigbuild` for static Linux musl, Xcode for macOS plus a `lipo` universal binary), runs `pf --version` on each runnable binary, and uploads the archives and `SHA256SUMS` as workflow artifacts. Tick `publish` to also create the GitHub Release `pf-v<version>`. Pushing a tag `pf-v<version>` does the same and always publishes. Bump `version` in `Cargo.toml` first so the binary reports the same number. More in [Releasing](docs/releasing.md).

## Source layout

| File | What |
| --- | --- |
| `src/cli.rs` | Command-line surface (clap) |
| `src/http.rs` | REST client, headers, envelope, error mapping |
| `src/planner.rs` | Pure order planner: validation and exact request bodies (unit-tested) |
| `src/wire.rs` | Status mapping, AMO window, P&L math, wire quantities |
| `src/feed.rs` | Websocket (rustls + tungstenite), binary feed codec, reconnecting feed |
| `src/qr.rs` | QR login and terminal rendering |
| `src/instruments.rs` | Instrument normalization, symbol syntax, index aliases |
| `src/app.rs` | Session, write gate, instrument resolution |
| `src/cmd_*.rs` | Commands |
| `src/tui/` | The full-screen terminal: one file per screen, plus order ticket, search palette, themes |

Protocol reference: [`../docs/broker/`](../docs/broker/01-auth-and-http.md) (`01-auth-and-http.md`, `02-orders-and-portfolio.md`, `03-market-data.md`).
