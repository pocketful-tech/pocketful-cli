# Orders and safety

`pf` is built so that an order is never sent by accident. This page explains the rules, in the order they are applied.

## The write gate

Every command that changes your account goes through one gate. That covers: `buy`, `sell`, `modify`, `cancel`, `exit`, `convert`, `gtt create|modify|cancel`, `watchlist create|rename|delete|add|remove`, and any `pf api` call that is not a known read.

| Step | Rule | Result |
| --- | --- | --- |
| 1 | **Read-only.** The profile is read-only, or `POCKETFUL_READONLY=1` | Refused with `ReadOnly`. Nothing is sent. `--dry-run` is still allowed |
| 2 | **Dry run.** `--dry-run` is set | Prints the exact request (method, URL, JSON body) and sends nothing. Exit code 0 |
| 3 | **Confirm above.** The order value is over your `confirm-above` limit | Always asks on a terminal, even with `--yes`. With no terminal it is refused (`ConfirmationRequired`) |
| 4 | **`--yes`.** Given, and step 3 did not apply | Sends |
| 5 | **No terminal and no `--yes`.** For example a script or an agent | Fails with `ConfirmationRequired`. Nothing is sent |
| 6 | **Terminal.** | Shows the summary and asks `<summary>. Send? [y/N]`. Anything but `y` or `yes` cancels (exit code 130) |

The default answer is **No**. A terminal means standard input and standard error are both terminals.

Writes are refused before any network call when the profile is read-only: `pf buy` on a read-only profile fails immediately, without even looking up the symbol.

### Dry run

```
pf buy RELIANCE 10 -p 2500 --dry-run
```

The text output starts with `DRY RUN  nothing was sent`, then the order summary, then the method and path of each request (for a normal order, `POST v1/orderapis/placeOrder`) followed by its meaningful fields, aligned in two columns. Empty placeholder fields are left out.

With `--json` the output is `{"ok":true,"dryRun":true,"requests":[{"method","url","body"}]}`. The token in a URL is replaced with `<redacted>`. In JSON mode a dry run skips the margin preview. A dry run does not need a read-write profile, so it is a safe way to check what an agent would send.

### Confirm above

```
pf config set confirm-above 200000       # rupees
pf config set confirm-above off          # turn it off
```

An order worth more than the limit always asks on a terminal, whatever `--yes` says. The value is the limit price times the quantity, or the last price times the quantity for market orders. It applies to `buy`, `sell`, `modify` and `gtt create`. It does not apply to `cancel`, `exit`, `convert` or watchlist edits, and it is **not** applied inside the full-screen terminal, whose ticket has its own review step.

### Never retried

Writes are sent exactly once. If the request times out, the connection drops, or the server answers with a 5xx error, `pf` cannot know whether the order went through. It reports that as an **unknown outcome**:

- Text mode: `error: ...: the request may or may not have been applied` with the hint `check pf orders before retrying`.
- JSON mode: `{"ok":false,"error":{"type":"OutcomeUnknown",...},"outcome":"unknown"}`.

What to do: run `pf orders` (or `pf order <ID>`) and see. Only place the order again if it is not there. Reads (not writes) are retried once on a network error.

In the full-screen terminal the same rule holds. An unknown outcome closes the ticket with a warning to check Orders first.

### Following an order

`pf buy ... --wait` follows the order on the live order channel (with order-book polling as a backup). It prints each status change and ends when the order is filled, rejected or cancelled. A rejection exits with code 1 and shows the exchange's reason (`OrderRejected`); a cancellation exits with `OrderCancelled`. If nothing final happens within 2 minutes it stops waiting, says the order is still working, and exits 0. `pf order <ID>` shows it later.

## Read-only profiles

```
pf login --read-only
pf profile set default --read-only true
pf profile set default --read-only false
```

Use one for dashboards, scripts that only read, and AI agents. Writes fail with:

```
error: Profile 'default' is read-only: nothing was sent
hint: pf profile set default --read-only false (or unset POCKETFUL_READONLY)
```

In the full-screen terminal, a read-only profile shows a `read-only` badge, refuses the order ticket, and refuses cancel, exit and convert. Sign-out is still allowed.

Read-only is a rule inside `pf`. It does not change what the token can do on Pocketful's side. If you need a hard guarantee, do not give a read-write token to the process.

## After-market orders (AMO)

`pf` decides whether an order is a regular order or an after-market order from the exchange's session times. You do not need to do anything.

- When the exchange is open, orders go to the regular endpoint.
- When it is closed, or it is a holiday, regular orders go to the AMO endpoint and `pf` tells you: `NSE is closed: this goes as an after-market order (AMO)`.
- Force it with `--amo yes` or `--amo no`. The default is `--amo auto`.
- If the session times cannot be read, `pf` warns and sends a regular order.
- Cover, bracket and iceberg orders cannot be placed after market hours, and AMO orders cannot have a trigger price. `pf` refuses these before sending. MTF orders are never AMO.
- In the terminal's order ticket, the header shows `[AMO]` when this applies.

`pf market` shows which exchanges are open, closed (AMO) or on holiday, with the AMO window.

## Pre-trade checks

Before anything is sent, `pf` checks the order against the instrument's rules and refuses with exit code 2 (`ValidationError`) when it is wrong. The checks include:

| Area | Checks |
| --- | --- |
| Instrument | Indices cannot be traded. The exchange must be supported |
| Quantity | A positive whole number. F&O: a multiple of the lot size, at least one lot. Not above the system maximum |
| Prices | Price, trigger, stop-loss and target are multiples of the tick size. The trigger is on the correct side of the price |
| Validity | `DAY` or `IOC`. Where IOC is not available (MTF, cover, bracket, AMO) the order goes as DAY and you are warned |
| Disclosed quantity | Whole number; not for F&O or MCX futures; regular DAY orders only; not more than the quantity; at least 10% of it (25% on MCX) |
| Cover | MIS only, NSE and BSE only, market or limit, stop-loss on the correct side of the price |
| Bracket | Needs a limit entry, a stop-loss and a target, each on the correct side |
| Iceberg | Not on MCX or MTF; limit or stop-limit only; legs at least the minimum for the freeze limit and no more than the quantity |
| GTT | NSE and BSE, delivery (CNC) only; needs trigger and price; stop-loss pairs are sell-only and the stop-loss trigger must be below the target trigger |
| Convert | Quantity within the position; a short CNC position cannot be converted |

Warnings do not stop the order, but you see them before you confirm:

- The price is outside today's price band (DPR).
- The instrument is under ASM/GSM surveillance.
- The required margin is more than your available funds.
- The quantity is above the freeze limit, so the exchange side will slice it into several orders.

For `buy` and `sell`, the preview line shows LTP, order value, margin, charges and available funds before the confirmation. `--no-preview` skips it. `pf margin` gives the same numbers without any order.

## A safe workflow for scripts and agents

1. Preview: `pf --json --dry-run buy RELIANCE 10 -p 2500`.
2. Show the preview to a person and get approval for that exact order.
3. Send: `pf --json -y buy RELIANCE 10 -p 2500 --wait`.
4. On `OutcomeUnknown`, check `pf --json orders` before doing anything else.

More in [Scripting](scripting.md).
