<div align="center">

# Pocketful CLI

**Trade and track markets from your terminal.** A command-line client and a full-screen trading terminal for [Pocketful](https://www.pocketful.in), in one small binary called `pf`.

[![Release](https://img.shields.io/github/v/release/pocketful-tech/pocketful-cli?filter=pf-v*&label=release&color=5266EB)](https://github.com/pocketful-tech/pocketful-cli/releases)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20macOS-5266EB)
![Rust](https://img.shields.io/badge/built%20with-Rust-000000?logo=rust)
![TLS](https://img.shields.io/badge/TLS-rustls-26A69A)
[![License: MIT](https://img.shields.io/badge/license-MIT-5266EB)](LICENSE)

<img src="docs/assets/banner.svg" alt="Pocketful CLI: a candlestick chart, a watchlist and the pf prompt in a terminal window" width="100%">

</div>

```sh
pf login --read-only           # sign in without the power to trade
pf                             # full-screen terminal: overview, market, chart, option chain, portfolio, orders, IPOs
pf buy RELIANCE 10 --dry-run   # see the exact request, send nothing
```

## Screenshots

![Market and Chart workspaces](docs/assets/screens-1.png)

<details>
<summary>More: option chain, search, help and themes</summary>

| Option chain and search | Help and theme picker |
| --- | --- |
| ![Option chain and search](docs/assets/screens-2.png) | ![Help and theme picker](docs/assets/screens-3.png) |

</details>

## Features -

| | |
| --- | --- |
| **Full-screen terminal** | Seven workspaces (Overview, Market, Chart, Option chain, Portfolio, Orders, IPO), each a board of panes you can focus, zoom and resize. Built on [ratatui](https://ratatui.rs). Keyboard and mouse. Six themes. |
| **Live data** | WebSocket market feed. Prices tick in place, the chart's last candle moves, and option chains show live IV and delta. The header shows whether the feed is live, idle or down. |
| **Safe orders** | Every write passes one gate: read-only profiles, `--dry-run`, a `Send? [y/N]` prompt that defaults to No, and no automatic retries. |
| **Built for scripts** | `--json` on every command, NDJSON for live streams, CSV for history, stable exit codes. Data goes to stdout and everything else to stderr. |
| **Works with AI agents** | Predictable output and a short [SKILL.md](SKILL.md) for agents that call `pf`. Give them a read-only profile. |
| **One small binary** | About 4 MB. No runtime, no OpenSSL, nothing else to install. |
| **Every platform** | Windows, Linux (static) and macOS, on x64 and ARM64. |

## Install

**Linux and macOS**

```sh
curl -fsSL https://raw.githubusercontent.com/pocketful-tech/pocketful-cli/production/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/pocketful-tech/pocketful-cli/production/scripts/install.ps1 | iex
```

The installers download the latest release, check its SHA-256 hash against `SHA256SUMS`, and stop if the hash does not match. Then they offer to sign you in: the terminal opens with a QR code to scan with the Pocketful app on one side, and password or email code plus MPIN on the other.

| Option | Meaning |
| --- | --- |
| `PF_VERSION` | Version to install, without the `pf-v` prefix. Default: latest |
| `PF_INSTALL_DIR` | Install folder. Default `~/.local/bin`, or `%LOCALAPPDATA%\pf\bin` on Windows |
| `PF_NO_LAUNCH` | Set it to skip the "sign in now?" question at the end |

You can also download an archive from [Releases](https://github.com/pocketful-tech/pocketful-cli/releases) and put `pf` on your `PATH`. See [Getting started](docs/getting-started.md#manual-download).

## Quick start

```sh
pf doctor              # checks the API, the session and the live feed; works before you sign in
pf login --read-only   # password + MPIN, or --qr, or --otp
pf                     # open the terminal
pf logout              # end the session and delete the saved token
```

A few commands to try (sample output):

```text
$ pf ltp NIFTY RELIANCE
NIFTY      24,180.50
RELIANCE    2,481.10

$ pf buy RELIANCE 1 -p 2400 --dry-run
(prints the HTTP method, URL and JSON body; nothing is sent)

$ pf chain NIFTY --greeks      # option chain with live IV, delta and OI
$ pf watch NIFTY BANKNIFTY     # live prices until Ctrl+C
```

Symbol formats: `RELIANCE`, `BSE:TCS`, `NIFTY`, `NFO:NIFTY26JAN24000CE`, `MCX:CRUDEOIL`, and `NSE:#2885` (by token).

## Keys

Press `?` in the terminal to see the keys for the current screen.

| Key | Action |
| --- | --- |
| `1` to `7` | Overview, Market, Chart, Option chain, Portfolio, Orders, IPO |
| `Tab` / `Shift-Tab` | Focus the next / previous pane |
| `z` | Zoom the focused pane (`Esc` or `z` restores it) |
| `=` | Resize panes: arrows move a divider, `Esc` ends. You can also drag a divider with the mouse |
| `/` or `Ctrl-K` | Search instruments and commands |
| `b` / `s` | Buy / sell the selected instrument |
| `c` / `o` | Chart / option chain of the selected instrument |
| `Enter` | Open the selected row in Chart |
| `[` `]` | Previous / next list, expiry or tab |
| `,` `.` | Previous / next chart interval |
| `+` `-` | Zoom a chart |
| `t` | Theme picker (also in search: type "theme") |
| `L` (Shift-L) | Sign out (asks first); when signed out, opens sign-in |
| `q` or `Ctrl-C` | Quit |

Full list: [Terminal guide](docs/terminal.md).

## Order safety

Every write (place, modify, cancel, exit, convert, GTT, watchlist edits) goes through one gate:

1. Read-only profiles, and `POCKETFUL_READONLY=1`, refuse every write.
2. `--dry-run` prints the exact request and sends nothing.
3. On a terminal, `pf` asks `Send? [y/N]`. The default is No.
4. Without a terminal (scripts, agents), a write needs `--yes`, or nothing is sent.
5. `pf config set confirm-above 200000` always asks before larger orders on a terminal.
6. Writes are never retried. If a request times out, `pf` says the outcome is unknown, so you check `pf orders` instead of placing the order twice.

Details: [Orders and safety](docs/orders-and-safety.md).

## Scripting

```sh
pf --json holdings | jq '.totals'
pf stream orders | jq -c 'select(.data.state=="rejected")'
pf --json -y buy RELIANCE 1 -p 2400 || echo "not placed"
pf history NIFTY -i 1d --days 365 --csv > nifty.csv
```

Exit codes: `0` success, `1` failure, `2` usage or validation error, `130` cancelled. With `--json`, errors look like `{"ok":false,"error":{"type","message","hint","code"}}`. More in [Scripting](docs/scripting.md).

## Documentation

| Guide | Contents |
| --- | --- |
| [Getting started](docs/getting-started.md) | Install, sign in, first commands |
| [Terminal guide](docs/terminal.md) | Every screen and key, the order ticket, search, themes |
| [CLI reference](docs/cli-reference.md) | Every command and flag, symbols, intervals |
| [Orders and safety](docs/orders-and-safety.md) | The write gate, `--dry-run`, `--yes`, AMO, pre-trade checks |
| [Scripting](docs/scripting.md) | JSON, exit codes, NDJSON, CSV, environment variables, agents |
| [Configuration](docs/configuration.md) | Config folder, profiles, token storage, themes |
| [Troubleshooting](docs/troubleshooting.md) | Session errors, colours and fonts, platform notes |
| [Releasing](docs/releasing.md) | Release workflow, installers, local builds |
| [SKILL.md](SKILL.md) | Short guide for AI agents that call `pf` |

## Build from source

Needs Rust 1.85 or newer (edition 2024).

```sh
git clone https://github.com/pocketful-tech/pocketful-cli
cd pocketful-cli
cargo build --release     # binary: target/release/pf (pf.exe on Windows)
```

Builds for several targets on one machine: `scripts/build-local.sh` or `scripts\build-local.ps1`. See [Releasing](docs/releasing.md#local-builds).

## Contributing

Bug reports and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) for setup, the checks every pull request must pass, and the rules for code that can trade. Changes are listed in [CHANGELOG.md](CHANGELOG.md).

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

## Security

Found a vulnerability? Do not open a public issue. Report it privately as described in [SECURITY.md](SECURITY.md).

## Privacy

`pf` sends no telemetry. It talks only to the Pocketful API and market feed. Your session token is kept in the system keychain where there is one (Windows Credential Manager, macOS Keychain), and otherwise in a config file that only your user can read. See [Configuration](docs/configuration.md).

## License

[MIT](LICENSE).

## Disclaimer

Trading involves risk. This software comes without warranty. Check every order before you send it.
