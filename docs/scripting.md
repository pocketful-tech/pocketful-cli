# Scripting and automation

`pf` is designed to be called from shell scripts, scheduled jobs and AI agents. The rules are simple and stable.

## Streams

- **Standard output carries data only**: tables, JSON, NDJSON, CSV.
- **Standard error carries everything else**: notices, hints, warnings, progress and prompts.
- `-q, --quiet` removes the notices, so only data remains.
- With `--json`, errors are also printed on standard output, as JSON, so one stream tells you everything. Without `--json`, errors go to standard error.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | Failure: network, API, session, read-only, confirmation required, rejected order, and so on |
| `2` | Usage or validation error: bad arguments, or an order that failed the [pre-trade checks](orders-and-safety.md#pre-trade-checks). Nothing was sent |
| `130` | Cancelled: you answered No at a prompt, or pressed `Ctrl+C` |

## The JSON envelope

Add `--json` (before or after the command).

**Success.** Read commands print their data directly, as one JSON document. There is no wrapper around it. Writes print `{"ok":true, ...}` with details (for example `orderId`, `kind`, `response`).

**Failure.**

```json
{
  "ok": false,
  "error": {
    "type": "SessionExpired",
    "message": "Session expired",
    "hint": "run `pf login`",
    "code": "..."
  }
}
```

| Field | Present when |
| --- | --- |
| `error.type` | Always. A short machine-readable name |
| `error.message` | Always |
| `error.hint` | There is a suggested fix |
| `error.code` | The broker gateway returned an error code |
| `error.status`, `error.response` | The gateway answered with an error body (HTTP status and the body) |
| `outcome` | Top level; `"unknown"` only for `OutcomeUnknown`. See [Never retried](orders-and-safety.md#never-retried) |

Error types you will meet:

| `type` | Meaning | What to do |
| --- | --- | --- |
| `MissingSession` | Not logged in | Ask a person to run `pf login`. Do not log in on their behalf |
| `SessionExpired` | The server rejected the token | Same |
| `ReadOnly` | The profile is read-only | Stop. Do not work around it |
| `ConfirmationRequired` | A write needs `--yes`, or is over `confirm-above` | Preview with `--dry-run`, get approval, then add `--yes` |
| `OutcomeUnknown` | A write may or may not have been applied | Check `pf orders` before anything else |
| `ValidationError`, `UsageError` | Bad arguments or order; nothing sent | Fix and retry |
| `NotFound` | Unknown symbol, order, profile, watchlist | |
| `NetworkError`, `Timeout` | Could not reach the server | Retry reads; check writes first |
| `ApiError` | The gateway refused the request | Read `message` and `response` |
| `OrderRejected`, `OrderCancelled` | `--wait` saw this final state | |
| `NotModifiable` | `modify` on an order that is no longer working | |
| `DoctorFailed` | `pf doctor` found a problem | |
| `Cancelled` | You declined a prompt | |

## Live output (NDJSON)

These commands print **one compact JSON object per line** and run until `Ctrl+C` (or `--duration`):

| Command | Line |
| --- | --- |
| `pf stream ticks SYM... [-m compact\|full\|depth\|greeks]` | A tick, with a `symbol` field. Always NDJSON |
| `pf stream orders` | `{"channel":"order\|trade\|position","time":<ms>,"data":{...}}`. Always NDJSON |
| `pf watch SYM... --json` | A tick with a `symbol` field. Without `--json` and not on a terminal, a plain text line per tick |
| `pf positions --live --json` | `{"time","totalPnl","positions":[...]}` on each refresh |
| `pf chain SYM --watch --json` | One full chain snapshot per line |
| `pf buy ... --wait --json` | One order object per status change |

Stop them from a script with `--duration <SECS>` or by closing the pipe.

## CSV history

```
pf history NIFTY -i 1d --days 365 --csv > nifty.csv
```

Columns: `time,open,high,low,close,volume`. Daily and longer candles use a date (`2026-12-29`); intraday candles use an ISO time with the IST offset (`2026-12-29T09:15:00+05:30`). `--csv` wins over `--json`.

## Examples

### bash, with jq

```
pf --json holdings | jq '.totals'
pf --json holdings | jq -r '.holdings[] | select(.pnl < 0) | "\(.symbol)\t\(.pnl)"'
pf --json positions | jq '.totalPnl'
pf --json orders --open | jq -r '.[] | "\(.id) \(.side) \(.symbol) \(.quantity)"'
pf --json ltp NIFTY RELIANCE | jq -r '.[] | "\(.symbol) \(.ltp)"'
pf stream orders | jq -c 'select(.data.state=="rejected")'

# Alert on a session problem
if ! out=$(pf --json funds); then
  echo "$out" | jq -r '.error.type + ": " + .error.message' >&2
fi

# Preview, then send
pf --json --dry-run buy RELIANCE 1 -p 2400 | jq .
pf --json -y buy RELIANCE 1 -p 2400 || echo "not placed"
```

### PowerShell

```powershell
$h = pf --json holdings | ConvertFrom-Json
$h.totals.pnl
$h.holdings | Where-Object { $_.pnl -lt 0 } | Select-Object symbol, pnl

pf history NIFTY -i 1d --days 365 --csv | Out-File nifty.csv -Encoding utf8
pf history NIFTY -i 1d --days 30 --csv | ConvertFrom-Csv | Select-Object -Last 5

$r = pf --json -y buy RELIANCE 1 -p 2400 | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { "not placed: $($r.error.type) $($r.error.message)" }
```

Do not use `2>&1` on `pf` in Windows PowerShell 5.1: it turns standard error lines into error records. Standard error is already shown for you.

### Scheduled jobs

A read-only profile is ideal for a job that only reports:

```
pf login -P reports --read-only --qr          # once, by a person
0 16 * * 1-5  pf -P reports --json summary > /var/reports/summary.json
```

For machines with no terminal at all, use `POCKETFUL_TOKEN` and `POCKETFUL_CLIENT_ID` (below), or `pf login --from-env`.

## Environment variables

| Variable | Meaning |
| --- | --- |
| `POCKETFUL_PROFILE` | Profile to use (same as `-P`) |
| `POCKETFUL_TOKEN` + `POCKETFUL_CLIENT_ID` | Use this session instead of the profile's. Both are required; a token alone is an error. The token is not saved |
| `POCKETFUL_READONLY` | Any value except empty, `0` or `false` refuses all writes |
| `POCKETFUL_ID`, `POCKETFUL_PASSWORD`, `POCKETFUL_MPIN` | Credentials for `pf login --from-env` only |
| `POCKETFUL_CONFIG_DIR` | Config folder (see [Configuration](configuration.md#config-folder)) |
| `POCKETFUL_NO_KEYRING` | `1` keeps the token in `config.json` instead of the OS credential store (`0`, `false` or empty: off) |
| `POCKETFUL_NO_CACHE` | `1` skips the on-disk instrument and search cache |
| `POCKETFUL_THEME` | Theme for the full-screen terminal (`photon-dark`, `photon-light`, `midnight`, `ocean`, `forest`, `mono`) |
| `POCKETFUL_DEBUG` | Trace HTTP and websocket calls on standard error (tokens redacted) |
| `POCKETFUL_API_BASE`, `POCKETFUL_FEED_HOST`, `POCKETFUL_QR_URL` | Endpoint overrides |
| `NO_COLOR` | No colours. `FORCE_COLOR=1` forces them; `COLUMNS` sets the table width |

Environment variables beat the matching `pf config` settings.

## Using `pf` with an AI agent

Give the agent a read-only profile and the file [SKILL.md](../SKILL.md). It tells the agent to:

- always pass `--json` and read standard output;
- stop and ask a person on `MissingSession` or `SessionExpired`, and never ask for a password or MPIN;
- preview every write with `--dry-run`, show it to a person, and only then send with `--yes`;
- treat `ReadOnly` as final;
- check `pf orders` after `OutcomeUnknown` instead of resending.

An agent must not run `pf` or `pf tui` with no command: that opens an interactive full-screen terminal. With `--json`, or without a terminal, a bare `pf` prints help and exits with code 2.
