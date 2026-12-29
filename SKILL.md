---
name: pocketful-cli
description: Use the `pf` command-line tool to read a Pocketful account (holdings, positions, orders, funds), market data (quotes, history, option chains) and to place or manage orders safely from scripts or agents.
---

# Using `pf` from an agent

Always pass `--json` and read stdout. Errors arrive as `{"ok":false,"error":{"type","message","hint"}}` (plus `code`,
`status` and `response` when the gateway sent them). The exit code is non-zero on any error: `2` for usage or
validation, `130` when a prompt was declined, `1` for anything else.

Never run `pf` or `pf tui` with no command: that opens the interactive full-screen terminal for a person (it needs a
real terminal and has no machine-readable output). Use the `--json` commands below. A bare `pf` with `--json`, or
without a terminal, only prints help and exits with code 2.

## Read (safe)

```
pf --json whoami
pf --json summary
pf --json holdings            # .holdings[], .totals
pf --json positions           # .positions[], .totalPnl
pf --json orders --open
pf --json search "hdfc bank"
pf --json quote NIFTY RELIANCE
pf --json history RELIANCE -i 1d --days 30
pf --json chain NIFTY --strikes 5 --greeks
pf --json market              # is the exchange open / in AMO?
pf --json alerts              # price alerts
pf --json ipo --status open   # IPOs; add --apps for your applications
```

If the error type is `MissingSession` or `SessionExpired`, stop and ask the user to run `pf login`. Never ask for
the password or MPIN, and never try to log in yourself.

## Write (orders, cancels, exits, GTT, watchlist edits)

1. Preview first: `pf --json --dry-run buy RELIANCE 10 -p 2500`. This prints the exact request and sends nothing. Without `--json`, dry-run prints a compact summary (`DRY RUN`, the order line, method + path and only the meaningful fields); agents should keep using `--json`.
2. Show the preview to the user and get explicit approval for that order.
3. Only then send it with `--yes`: `pf --json -y buy RELIANCE 10 -p 2500 --wait`.

- Without `--yes`, a write fails with `ConfirmationRequired` and nothing is sent.
- On a read-only profile it fails with `ReadOnly`; do not try to work around that.
- On `OutcomeUnknown`, run `pf --json orders` before trying again. Never resend blindly.

Quantities are in units, not lots, unless `--lots` is given. F&O quantities must be multiples of the lot size
(`pf --json instrument SYMBOL` gives `lotSize` and `tickSize`).

Indices are shown and accepted as `NSE:Nifty 50` / `BSE:SENSEX` (type `index`). Symbol lookups are cached on disk until 08:00 IST; set `POCKETFUL_NO_CACHE=1` to bypass.

More detail for people and agents: `docs/scripting.md` (JSON envelope, exit codes, NDJSON streams), `docs/orders-and-safety.md`
(how writes are gated) and `docs/cli-reference.md` (every command and flag). The full-screen terminal is described in
`docs/terminal.md`; its sign-in, order ticket and confirmations are for a person at the keyboard.
