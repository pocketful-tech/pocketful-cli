# CLI reference

Every command and flag of `pf`, grouped by area. It follows `pf --help` and `pf <command> --help`; those are the final word for your installed version.

```
pf [GLOBAL OPTIONS] <COMMAND> [ARGS]
pf help <command>
```

With no command, `pf` opens the [full-screen terminal](terminal.md) when it runs on a terminal.

## Global options

These work on every command and may be written before or after the command name.

| Option | Meaning |
| --- | --- |
| `--json` | Machine-readable JSON on standard output. Errors become `{"ok":false,"error":{...}}`. See [Scripting](scripting.md) |
| `-P, --profile <NAME>` | Profile (account) to use. Env: `POCKETFUL_PROFILE` |
| `-y, --yes` | Send writes without asking. Required for writes when there is no terminal |
| `--dry-run` | Print the exact request a write would send, and send nothing |
| `--debug` | Trace HTTP and websocket calls on standard error, tokens redacted. Env: `POCKETFUL_DEBUG` (a false value such as `0` or `false` turns it off) |
| `-q, --quiet` | Only data on standard output; no notices |
| `--no-color` | No colours. Also set by the `NO_COLOR` environment variable |
| `--timeout <SECS>` | HTTP timeout in seconds (default 20) |
| `-h, --help`, `-V, --version` | Help, version |

## Symbols

Anywhere a command takes a symbol:

| You type | Means |
| --- | --- |
| `RELIANCE` | Equity. NSE first, then BSE |
| `NSE:RELIANCE`, `BSE:TCS` | Equity on a named exchange |
| `NIFTY`, `BANKNIFTY`, `FINNIFTY`, `MIDCPNIFTY`, `SENSEX`, `BANKEX`, `INDIAVIX` (also `VIX`) | Index nicknames. `NIFTYIT`, `NIFTYMIDCAP50`, `NIFTYNXT50` work too |
| `NSE:Nifty 50`, `NSE_INDICES:Nifty 50` | An index by its full name |
| `NFO:NIFTY26JAN24000CE` | A derivative by trading symbol (options, futures) |
| `MCX:CRUDEOIL` | A commodity |
| `NSE:#2885` or `#2885` | By exchange token (no exchange means NSE) |

Exchanges: `NSE`, `BSE`, `NFO`, `BFO`, `MCX`, `CDS`. Indices cannot be traded; they can be quoted, charted and used for option chains.

Symbol look-ups are cached on disk until 08:00 IST the next morning (see [Configuration](configuration.md#search-cache)).

## Intervals and times

`pf history -i` accepts: `1m 2m 3m 5m 10m 15m 30m 45m 1h 2h 3h 4h 1d 1w 1M`. Note that `1m` is one minute and `1M` is one month. Weekly and monthly candles are built from daily candles.

Times for `--from` and `--to` are IST wall-clock time:

| Form | Example |
| --- | --- |
| Date | `2026-01-01` |
| Date and time | `"2026-01-01 09:15"`, `2026-01-01T09:15:00` |
| Words | `now`, `today`, `yesterday` |
| Relative (units `m` `h` `d` `w` `y`) | `-30d`, `-90m`, `-2w` |
| Epoch seconds or milliseconds | `1798525800` |

## Account

| Command | What it does |
| --- | --- |
| `pf login [options]` | Sign in. See the table below and [Getting started](getting-started.md#2-sign-in) |
| `pf logout` | Sign out of the profile and forget its token |
| `pf whoami` | Show the signed-in account and check the session |
| `pf profile list` (`ls`) | List profiles: current one, client id, signed in / expired, read-only |
| `pf profile use <NAME>` | Make a profile the default |
| `pf profile set <NAME> --read-only <true\|false>` | Change a profile's options |
| `pf profile remove <NAME>` (`rm`) | Delete a profile and its token |
| `pf funds` | Available margin, used margin and balances |
| `pf holdings [--sort <KEY>]` | Demat holdings with P&L. Keys: `name`, `value` (default), `pnl`, `day`, `pct` |
| `pf positions [--open] [--closed] [--live]` | Positions with MTM. `--live` refreshes from the feed until `Ctrl+C` |
| `pf summary` | One-screen summary: funds, holdings, positions, working orders |
| `pf orders [--open] [--done]` | Order book. `--open`: working orders. `--done`: completed, rejected, cancelled |
| `pf order <ID>` | One order in detail |
| `pf trades` | Executed orders (fills) today |

`pf login` options:

| Option | Meaning |
| --- | --- |
| `--id <ID>` | Client id or registered email |
| `--qr` | Scan a QR code with the Pocketful app. Cannot be combined with `--otp`, `--token-stdin` or `--from-env` |
| `--otp` | Email one-time code instead of a password. Needs `--id <email>` |
| `--token-stdin` | Read an existing auth token from standard input. Needs `--id <client id>` |
| `--from-env` | Non-interactive: `POCKETFUL_ID`, `POCKETFUL_PASSWORD`, `POCKETFUL_MPIN` |
| `--forgot-password` | Email a password-reset link |
| `--forgot-mpin` | Reset the MPIN (verifies your PAN; set a new MPIN at the next login) |
| `--unblock` | Unblock an account after too many attempts |
| `--read-only` | Make this profile read-only |

## Market data

| Command | What it does |
| --- | --- |
| `pf search <TEXT>... [-e <EXCHANGES>] [-n <LIMIT>]` | Search instruments. `-e` is comma separated (`NSE,BSE,NFO,BFO,MCX,CDS`); `-n` defaults to 20. Matching indices are listed first |
| `pf instrument <SYMBOL>` | Contract details: lot, tick, freeze quantity, price band, surveillance flags |
| `pf ltp <SYMBOL>...` | Last traded price |
| `pf quote <SYMBOL>...` | Full quote (OHLC, volume, bid/ask, OI) from the live feed |
| `pf depth <SYMBOL>` | Market depth, 5 levels |
| `pf market` | Session status per exchange: open, closed (AMO), holiday, with hours |
| `pf history <SYMBOL> [options]` | Historical candles. See below |
| `pf chain <UNDERLYING> [options]` | Option chain. See below |
| `pf watch <SYMBOL>... [--duration <SECS>]` | Live ticker table (a plain line per tick when not on a terminal; NDJSON with `--json`) |

`pf history`:

| Option | Meaning |
| --- | --- |
| `-i, --interval <INTERVAL>` | See [Intervals](#intervals-and-times). Default `1d` |
| `--from <TIME>` | Start. Cannot be combined with `--days` |
| `--to <TIME>` | End (default now) |
| `--days <N>` | Days back from `--to`. Default: 4 for minute intervals, 60 for hours, 365 for `1d`, 3 years for `1w`, 10 years for `1M` |
| `-n, --last <N>` | Keep only the last N candles |
| `--csv` | CSV output: `time,open,high,low,close,volume` |

`pf chain`:

| Option | Meaning |
| --- | --- |
| `<UNDERLYING>` | `NIFTY`, `BANKNIFTY`, `SENSEX`, `RELIANCE`, `MCX:CRUDEOIL` ... |
| `-e, --expiry <EXPIRY>` | `YYYY-MM-DD`, `02SEP25`, or the number from the expiry list. Default: nearest |
| `-s, --strikes <N>` | Strikes on each side of the at-the-money strike (default 10) |
| `-g, --greeks` | Add live IV, delta and open interest from the feed. Without it, prices are the last close |
| `-w, --watch` | Keep refreshing; implies `--greeks`. With `--json`, one JSON object per line |
| `--expiries` | List the expiries only |

`pf stream`:

| Command | What it does |
| --- | --- |
| `pf stream ticks <SYMBOL>... [-m <MODE>] [--duration <SECS>]` | One JSON object per tick, per line. Modes: `compact`, `full` (default), `depth`, `greeks` |
| `pf stream orders [--duration <SECS>]` | Your order, trade and position updates, one JSON object per line: `{"channel","time","data"}` |

Streams run until `Ctrl+C` unless `--duration` is given. They always print NDJSON, with or without `--json`.

## Trading

Every command in this section is a write (except `margin`). See [Orders and safety](orders-and-safety.md) for how each one is gated.

### buy and sell

```
pf buy <SYMBOL> <QTY> [options]
pf sell <SYMBOL> <QTY> [options]
```

The order type comes from the flags: no price and no trigger is **market**; `--price` is **limit**; `--trigger` alone is **SL-M**; both is **SL**.

| Option | Meaning |
| --- | --- |
| `<QTY>` | Quantity in shares or units. For F&O, a multiple of the lot size (see `--lots`) |
| `--lots` | Treat `<QTY>` as a number of lots |
| `-p, --price <PRICE>` | Limit price (omit for a market order) |
| `-t, --trigger <PRICE>` | Trigger price |
| `--product <cnc\|nrml\|mis\|mtf>` | Product. Default: CNC on NSE/BSE, NRML on F&O and MCX |
| `--mis` | Intraday. Same as `--product mis`. Cannot be combined with `--product` |
| `--ioc` | Immediate-or-cancel validity (default is day) |
| `--sl <PRICE>` | Stop-loss. Makes a cover order (MIS); with `--target`, a bracket order |
| `--target <PRICE>` | Target for a bracket order. Needs `--sl` and `--price` |
| `--iceberg` | Iceberg order, split into legs |
| `--legs <N>` | Iceberg legs. Default: the minimum for the freeze limit. Needs `--iceberg` |
| `--disclosed <QTY>` | Disclosed quantity |
| `--amo <auto\|yes\|no>` | After-market routing. Default `auto`: decided from the exchange session |
| `-w, --wait` | Follow the order on the live feed until it is filled, rejected or cancelled (gives up after 2 minutes) |
| `--no-preview` | Skip the margin and charges preview |

```
pf buy RELIANCE 10                          # market, CNC
pf buy RELIANCE 10 -p 2500                  # limit
pf sell RELIANCE 10 -t 2450                 # SL-M
pf sell RELIANCE 10 -p 2448 -t 2450         # SL
pf buy SBIN 100 --mis --sl 790              # cover order
pf buy SBIN 100 -p 800 --sl 790 --target 820   # bracket order
pf buy NFO:NIFTY26JAN24000CE 2 --lots       # F&O by lots
pf buy NFO:NIFTY26JAN24000CE 3600 -p 120 --iceberg --legs 4
pf buy RELIANCE 10 -p 2500 --wait
```

### margin

```
pf margin <SYMBOL> <QTY> [--side buy|sell] [-p <PRICE>] [--product <P>] [--lots]
```

Margin and charges for an order, without placing it. Not a write.

### modify, cancel, exit, convert

| Command | What it does |
| --- | --- |
| `pf modify <ID> [--qty <N>] [-p <PRICE>] [-t <TRIGGER>] [--market] [--sl <P>] [--target <P>] [--ioc]` | Modify a working order. Anything you leave out keeps its value. `--market` switches to a market order (cannot be combined with `--price`). `--sl` and `--target` apply to cover and bracket orders |
| `pf cancel <ID>... \| --all` | Cancel working orders, or every working order with `--all` |
| `pf exit <SYMBOL>... [--all] [--product <P>]` | Square off open positions at market. `--all` with no symbols exits every open position. `--product` limits it to one product |
| `pf convert <SYMBOL> [--to <P>] [--from <P>] [--qty <N>]` | Convert a position's product. Default target: MIS goes to CNC or NRML, anything else goes to MIS. `--from` picks one when the symbol has several positions. `--qty` defaults to all |

### GTT

Good-till-triggered orders (NSE and BSE, delivery only).

| Command | What it does |
| --- | --- |
| `pf gtt list` (`ls`) | List GTT orders |
| `pf gtt create <SYMBOL> <QTY> -t <TRIGGER> [-p <PRICE>] [--sell [--sl-trigger <X> [--sl-price <Y>]]]` | Create a GTT. `-p` is the limit price of the order placed when triggered (default: the trigger). `--sl-trigger` makes a one-cancels-other pair (target plus stop-loss) and is for sell orders only; `--sl-price` needs `--sl-trigger` |
| `pf gtt modify <ID> [--qty <N>] [-t <T>] [-p <P>] [--sl-trigger <X>] [--sl-price <Y>]` | Change a GTT |
| `pf gtt cancel <ID>` | Cancel a GTT |

```
pf gtt create RELIANCE 10 --trigger 2400 --price 2395
pf gtt create RELIANCE 10 -t 2800 -p 2795 --sell --sl-trigger 2200 --sl-price 2195
```

## Price alerts and IPOs

Both are read-only. Both take `--json`.

| Command | What it does |
| --- | --- |
| `pf alerts` | List your price alerts: id, symbol, exchange, condition, price, status, frequency and note |
| `pf ipo [--status <STATE>] [--apps]` | List IPOs. `--status` shows only one state: `open`, `upcoming`, `closed` or `listed` (default: all). `--apps` shows your IPO applications instead (symbol, applied date, quantity, price, amount, status). `--status` and `--apps` cannot be combined |

```
pf alerts
pf ipo --status open
pf ipo --apps --json
```

Pausing or deleting an alert is done in the [terminal](terminal.md#orders-6). `pf` does not apply for IPOs.

## Watchlists

`pf watchlist` (alias `wl`). Names are 1 to 20 characters. Lists are found by name (any case) or id.

| Command | What it does |
| --- | --- |
| `pf watchlist list` (`ls`) | All watchlists |
| `pf watchlist show <NAME>` | The instruments of one watchlist, with prices |
| `pf watchlist create <NAME>` | Create (write) |
| `pf watchlist rename <NAME> <NEW_NAME>` | Rename (write) |
| `pf watchlist delete <NAME>` (`rm`) | Delete (write) |
| `pf watchlist add <NAME> <SYMBOL>...` | Add symbols (write) |
| `pf watchlist remove <NAME> <SYMBOL>...` | Remove symbols (write) |

## Tools

| Command | What it does |
| --- | --- |
| `pf doctor` | Checks the config folder, API reachability, your session, and the market feed. Exits non-zero if a check fails |
| `pf config show` | Print settings and paths |
| `pf config path` | Print the config file path |
| `pf config set <KEY> <VALUE>` | Keys: `api-base` (an `https://` URL), `feed-host`, `qr-url` (a `wss://` URL), `confirm-above` (rupees or `off`). An empty value resets the key |
| `pf api <METHOD> <PATH> [options]` | Raw API call. See below |
| `pf completion <SHELL>` | Print a shell completion script: `bash`, `zsh`, `fish`, `powershell`, `elvish` |
| `pf tui` | The full-screen terminal |

`pf api`:

| Option | Meaning |
| --- | --- |
| `<METHOD>` | `GET`, `POST`, `PUT` or `DELETE` |
| `<PATH>` | Relative to the API base, for example `v1/info/session`. Full URLs are refused, so your token never goes to another host |
| `-Q, --query <K=V>` | Query parameter; repeat for more. A value of `@me` becomes your client id |
| `-b, --body <JSON>` | JSON body, `@file` to read a file, or `-` for standard input. `@me` inside any string is replaced with your client id |
| `--raw` | Print the whole response envelope, not just `data` |

```
pf api GET v1/info/session
pf api POST v1/orderapis/pendingOrder --body '{"clientId":"@me","type":"pending"}'
```

`GET` calls, and paths containing `fetch`, `pendingOrder`, `completedOrder`, `getPositions`, `scripInfo`, `lastTradedPrice`, `chartData`, `getProfile`, `marginCalculations`, `brokerCharges` or `optionchain`, are treated as reads and run directly. Any other call is treated as a write and goes through the same [gate](orders-and-safety.md) as an order.

Shell completions:

```
pf completion bash > ~/.local/share/bash-completion/completions/pf
pf completion zsh  > ~/.zfunc/_pf
pf completion powershell | Out-String | Invoke-Expression
```

## Output conventions

- Tables, key/value blocks, JSON and CSV go to standard output. Notices, hints, warnings and prompts go to standard error.
- Money uses Indian digit grouping (`1,23,456.70`).
- Times are IST.
- Colours turn off when output is not a terminal, with `--no-color`, with `--json`, or when `NO_COLOR` is set. `FORCE_COLOR=1` turns them on for pipes. `COLUMNS` sets the table width.
