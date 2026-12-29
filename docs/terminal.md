# The full-screen terminal

`pf` (with no arguments, on a terminal) or `pf tui` opens a full-screen trading terminal: watchlists, charts, option chains, portfolio and orders in one window, with live prices. It is part of the same binary; there is nothing else to install.

![Market, Chart, Option chain and Portfolio](assets/screens-1.png)

Quick help is always one key away: press `?` for the key list of the screen you are on.

## Layout

```
 pf  1 Market  2 Chart  3 Option chain  4 Portfolio  5 Orders      ● live  NAME · AB1234  14:42:42 IST   <- header
 ...the current screen...                                                                            <- body
 ↑↓ move  Enter chart  ...screen keys...                              / search  ? help  q quit        <- footer
```

| Part | What it shows |
| --- | --- |
| Header, left | The `pf` badge and five tabs. The active tab is highlighted. Click a tab, or press `1` to `5` |
| Header, right | A spinner while data loads; the feed state; your name and client id; a yellow `read-only` badge on read-only profiles; the clock in IST |
| Feed state | `● live` (green), `● live · idle 4m` (connected, but no prices for over 10 seconds: market closed or quiet), `● connecting`, `● offline` (red), `○ no feed` (not signed in) |
| Body | One screen at a time (below) |
| Footer | The keys of the current screen, then `/ search`, `? help`, `q quit` |
| Toasts | Short messages at the bottom right: info, success (`✓`), warning (`!`) and error (`✗`). Up to four at once; they fade after 5 seconds (errors after 9) |

Dialogs (search, help, order ticket, confirmations, sign-in) open on top of the screen and take every key until you close them with `Esc`.

## Keys that work everywhere

| Key | Action |
| --- | --- |
| `1` `2` `3` `4` `5` | Market, Chart, Option chain, Portfolio, Orders |
| `Tab` / `Shift-Tab` | Next / previous screen (only where the current screen does not use Tab itself) |
| `/` or `Ctrl-K` | Search instruments and commands |
| `b` / `s` | Buy / sell the selected instrument (opens the order ticket) |
| `c` | Open the selected instrument in Chart |
| `o` | Open the selected instrument's option chain |
| `t` | Theme picker |
| `?` | Help for this screen |
| `q` | Quit |
| `Ctrl-C` | Quit, from anywhere (even inside a dialog or a text field) |
| `Esc` | Close the dialog; clear the crosshair on Chart |

"Selected instrument" means the row under the cursor: a watchlist row, the chart symbol, the chain strike and side, a position or holding, or an order. While a text field is open (for example the `a` prompt on Market), keys go to the field first, so `q` types a `q`. Press `Esc` to leave the field.

Some screens use `b`, `s`, `c` or `o` themselves; the screen wins. For example `r` is "refresh" on most screens but "RSI" on Chart (Chart reloads with `R`).

## Market (1)

The watchlist screen. A strip on top shows each exchange's status (for example `NSE open till 15:40`). The left side is the list; the right side shows the quote and market depth of the selected row.

| Key | Action |
| --- | --- |
| `Up` `Down` or `k` `j` | Move. `PgUp` `PgDn` page; `Home` `g` / `End` `G` first / last |
| `Left` `Right`, `h` `l`, `[` `]` | Previous / next list |
| `Enter` | Open the selected instrument in Chart |
| `a` | Add a symbol to **My list**: type it (for example `INFY`) and press `Enter` |
| `d` or `Delete` | Remove the selected row from My list |
| `Tab` / `Shift-Tab` | Move focus between list, quote and depth panes |
| `r` | Reload watchlists, indices and market status |
| `b` `s` `c` `o` | Trade, chart or chain the selected row |

Lists:

- **Indices** is built in: Nifty 50, Nifty Bank, Nifty Fin Service, Nifty Midcap Select, Sensex, Bankex, India VIX.
- **My list** is yours. Add with `a` (or pick an instrument in search), remove with `d`. It is saved in `tui-mylist.json` in the [config folder](configuration.md#config-folder) and comes back next time.
- Your Pocketful watchlists appear as further tabs. They are read-only in the terminal; change them with `pf watchlist add|remove` (see the [CLI reference](cli-reference.md#watchlists)).

Prices flash briefly on each tick. The quote pane shows open, high, low, previous close, the 52-week range and a tick sparkline. Indices have no market depth.

## Chart (2)

Candlesticks with volume, optional indicators, a crosshair with an OHLCV readout, and live updates from the feed. It opens with NIFTY on first use; press `Enter` on any row elsewhere to chart that instrument.

| Key | Action |
| --- | --- |
| `Left` `Right` | Move the crosshair one bar |
| `Shift-Left` `Shift-Right`, `PgUp` `PgDn` | Pan |
| `Home` / `End` | Jump to the oldest loaded bar / back to the latest |
| `+` `-` | Zoom in / out (five levels) |
| `,` `.` (also `<` `>`, `I` `i`) | Previous / next interval |
| `f` | Fit the zoom to the window |
| `m` | SMA 20 (on by default) |
| `e` | EMA 50 |
| `g` | Bollinger bands (20, 2) |
| `w` | VWAP |
| `r` | RSI 14 pane |
| `M` | MACD (12, 26, 9) pane |
| `v` | Volume (on by default) |
| `R` | Reload candles |
| `Esc` | Clear the crosshair |

Intervals and how much history the first load fetches:

| Interval | `1m` | `3m` | `5m` | `15m` | `30m` | `1h` | `4h` | `1D` | `1W` | `1M` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Days of history | 5 | 15 | 30 | 90 | 180 | 365 | 730 | 1095 | 1825 | 3650 |

Scroll or zoom back to the oldest bar (`Home`, `PgUp`, `Shift-←`, mouse wheel) and older history loads automatically, one window at a time, until the panel says `start of history`. The view stays on the same candles while older ones are added.

Live ticks update the last candle. Intraday intervals start a new candle at each boundary (aligned to 09:15 IST on NSE, BSE, NFO and BFO); `1D`, `1W` and `1M` start a new candle on a new trading day, week or month.

The default is `1D`. Chart needs at least about 44 x 11 characters; smaller windows show a message asking you to enlarge the window.

## Option chain (3)

Mirrored calls and puts around the strike column, with open-interest bars, the spot price as a divider line, and a header with the spot, the day's change, days to expiry, PCR, max pain, ATM strike and lot size. Expiries are tabs across the top. It opens with NIFTY.

| Key | Action |
| --- | --- |
| `Up` `Down` or `k` `j` | Move between strikes. `PgUp` `PgDn` page; `Home` / `End` first / last strike |
| `Left` `Right` or `h` `l` | Select the call side / the put side |
| `[` `]` | Previous / next expiry |
| `g` | Greeks on or off (live IV and delta) |
| `a` | Jump to the at-the-money strike |
| `u` | Type another underlying (`NIFTY`, `BANKNIFTY`, `RELIANCE`, `MCX:CRUDEOIL` ...) and press `Enter` |
| `r` | Reload |
| `Enter` | Buy ticket for the selected contract |
| `s` | Sell ticket for the selected contract |
| `c` | Chart the selected contract |

Live prices are subscribed only for the strikes you can see, so scrolling stays light.

## Portfolio (4)

Summary cards (day P&L, total P&L, holdings value, holdings day change, available margin) over three tabs. It reloads every 30 seconds while on screen, and straight away when a position or trade update arrives.

| Key | Action |
| --- | --- |
| `[` `]` or `Tab` `Shift-Tab` | Positions, Holdings, Funds |
| `Up` `Down` or `k` `j` | Move. `PgUp` `PgDn` page; `Home` `g` / `End` `G` first / last |
| `Enter` | Chart the selected position or holding |
| `r` | Refresh |
| `x` | (Positions) Exit the selected position at market, after a confirmation |
| `X` | (Positions) Exit **all** open positions at market, after a danger confirmation |
| `v` | (Positions) Convert the selected position to its other product (MIS to CNC or NRML, otherwise to MIS). Whole position; no order is placed |
| `o` | (Holdings) Cycle the sort: value, P&L, day change, name |

A short CNC position cannot be squared off or converted here. On a read-only profile `x`, `X` and `v` show a warning and do nothing.

## Orders (5)

Tabs: **Open**, **Executed**, **All**, **Trades**, **GTT**. A detail pane shows the selected order, including its status timeline and rejection reason. Data reloads every 15 seconds while on screen; live order and trade pushes update rows at once and raise a toast (for example when an order fills or is rejected).

![Orders, Order ticket and Search](assets/screens-2.png)

| Key | Action |
| --- | --- |
| `Tab` `Shift-Tab`, `[` `]`, `Left` `Right`, `h` `l` | Switch tab |
| `Up` `Down` or `k` `j` | Move. `PgUp` `PgDn` page; `Home` `g` / `End` `G` first / last |
| `Enter` | Show or hide the detail pane. While it has focus, `j` `k` `PgUp` `PgDn` scroll it and `Esc` or `Enter` returns |
| `m` | Modify the selected open order (opens the ticket in modify mode) |
| `x` | Cancel the selected open order; on the GTT tab, cancel the selected GTT |
| `X` | Cancel **all** open orders (danger confirmation) |
| `c` | Chart the selected order's instrument |
| `r` | Refresh |

Only open orders can be modified or cancelled. Bracket and cover orders may square off related positions when cancelled; the confirmation says so. Creating or modifying a GTT is not available in the terminal; use `pf gtt` (see the [CLI reference](cli-reference.md#gtt)).

## Order ticket

`b` or `s` opens the ticket for the selected instrument (the second screenshot above shows it). That screenshot was taken with a preview-only harness on a read-only profile; the real terminal refuses to open the ticket on a read-only profile. Quantities for NSE and BSE are in shares. For F&O and MCX they are in lots, and the ticket shows the resulting quantity (`= 150 qty`).

| Field | Choices |
| --- | --- |
| Side | BUY / SELL (`b` `s` flips it) |
| Product | CNC or MIS on NSE/BSE (and MTF when the stock is eligible); NRML or MIS on F&O and MCX |
| Type | Limit, Market, SL (stop-limit), SL-M (stop-market) |
| Quantity | Whole number; lots for F&O and MCX |
| Price | For Limit and SL. Pre-filled from the last price |
| Trigger | For SL and SL-M |
| Validity | DAY or IOC |
| Advanced | `a` opens Stop-loss and Target (cover and bracket orders; NSE and BSE only, and intraday) |

| Key | Action |
| --- | --- |
| `Tab` `Shift-Tab` | Next / previous field |
| `Up` `Down` | In a number field: step by one tick (quantity: by one). On a choice: move focus |
| `Left` `Right`, `Space` | Change a choice |
| `Enter` | Next field; on the button, review the order |
| `Ctrl-S` | Review the order |
| `Ctrl-U` | Clear the field |
| `Esc` | Close the ticket |

The right side of the ticket shows market depth, the day's price band, and an estimate (order value, margin, charges, available funds, funds after the order) that refreshes about 0.4 seconds after you stop typing. Mistakes are marked beside the field as you type (lot size, tick size, trigger on the wrong side of the price, and so on). Warnings (price outside the band, ASM/GSM surveillance, margin short) are shown in yellow. When the exchange is closed the ticket switches to an after-market order and tags it `[AMO]`.

**Review, then send.** Reviewing shows the full order. `Enter` or `y` sends it, once. `Esc`, `n` or `Backspace` goes back to editing. If the request fails you stay in the ticket with the reason; if the outcome is unknown the ticket closes with a warning telling you to check Orders first. Nothing is ever retried. See [Orders and safety](orders-and-safety.md).

The ticket has no iceberg or disclosed-quantity fields, and the `confirm-above` setting is not applied to it (the review step is its confirmation). Use `pf buy --iceberg` or `--disclosed` on the command line for those.

## Confirmation dialogs

Exits, conversions, cancels and sign-out ask before they send. The focus starts on **No**.

| Key | Action |
| --- | --- |
| `y` | Yes |
| `Left` `Right`, `Tab`, `h` `l` | Move focus between No and Yes |
| `Enter` | Press the focused button |
| `Esc`, `n`, `q` | No |

## Search and commands (`/` or `Ctrl-K`)

One box searches instruments and runs commands. Type a name or symbol; results arrive after a short pause (about a quarter of a second). Indices come first. Searches cover NSE, BSE, NFO, BFO and MCX and show up to 40 results. Each row shows a badge (`INDEX`, `EQ`, `FUT`, `CE`, `PE`, `ETF`, `MCX`), the exchange, the name, the expiry and the lot size.

![Help and Theme picker](assets/screens-3.png)

| Key | Action |
| --- | --- |
| `Up` `Down`, `Tab` `Shift-Tab`, `Ctrl-N` `Ctrl-P` | Move through results. `PgUp` `PgDn` page |
| `Enter` | On an instrument: show it on Market (adds it to My list unless it is already in a list). On a command: run it |
| `Ctrl-G` or `Alt-C` | Open the instrument in Chart |
| `Ctrl-O` | Open its option chain |
| `Ctrl-B` / `Ctrl-S` | Buy / sell ticket |
| `Esc` | Close |

With an empty box the list shows your recent searches (this session only, the last eight) and all commands. Typing filters the commands too:

| Command | Does |
| --- | --- |
| Go to Market / Chart / Option chain / Portfolio / Orders | Switch screen |
| Theme: `<name>` | Set and save a theme |
| Choose theme... | Open the theme picker (`t`) |
| Reload session | Re-check the saved session and restart the live feed |
| Sign out | Ask, then forget the saved token (same as `pf logout`). Allowed on read-only profiles |
| Quit | Leave |

## Themes

`t` (or the "Choose theme..." command) opens the picker. Moving the highlight previews the theme at once.

| Key | Action |
| --- | --- |
| `Up` `Down`, `j` `k`, `Tab` `Shift-Tab`, mouse wheel | Move |
| `Home` / `End` | First / last |
| `Enter` | Keep the theme and save it |
| `Esc`, `q`, `T` | Cancel and restore the previous theme |

| Theme | Look |
| --- | --- |
| `photon-dark` | Pocketful brand, dark. The default |
| `photon-light` | Pocketful brand, light |
| `midnight` | Black with amber accents |
| `ocean` | Deep blue |
| `forest` | Dark green |
| `mono` | No colour, only bold and reverse. For `NO_COLOR`, screen readers and monochrome terminals |

The choice is saved in `tui.json` in the [config folder](configuration.md#themes-file) and used next time. Which theme wins at start-up: `POCKETFUL_THEME` (if set to a valid name), then `mono` if you passed `--no-color` or set `NO_COLOR`, then the saved choice, then `photon-dark`.

Themes use 24-bit colour. Terminals without it get the nearest 256-colour match. See [Troubleshooting](troubleshooting.md#the-terminal-looks-wrong).

## Mouse

Mouse support is on. In most terminals you must hold a modifier key (usually `Shift`) to select text while it is on.

| Where | Mouse |
| --- | --- |
| Header | Click a tab |
| Market | Click a row, a list tab or a pane; wheel scrolls the list |
| Chart | Click or drag to place the crosshair; click an interval chip; wheel zooms; `Shift`+wheel pans |
| Option chain | Click an expiry tab or a strike row (left of the strike picks calls, right picks puts); wheel scrolls |
| Portfolio | Click a tab or a row; wheel moves |
| Orders | Click a tab or a row (on narrow windows, click the selected row again for details); wheel moves or scrolls the detail pane |
| Search, themes | Wheel moves the highlight |

## Window size

An 80 x 24 window is enough for every screen. Bigger is better: the screenshots are 160 x 45. Layouts adapt:

- Market shows the quote and depth beside the list from about 70 columns.
- Portfolio hides the summary cards below 14 rows.
- Chart needs about 44 x 11.
- The order ticket is 72 x 24 and drops its right-hand panel when narrow.
- The QR sign-in needs room for the code; if the window is too small it says so and shows the path of a PNG you can open instead.

## Sign-in inside the terminal

With no saved session for the profile, a sign-in dialog opens: `1` scan a QR code with the Pocketful app, `2` client id + password + MPIN, `3` email one-time code, `4` quit and use `pf login`. Typed secrets are masked and wiped after they are sent. Only the session token is saved. Press `r` on the first screen to tick **Read-only** before you choose a method: the profile is then saved read-only, exactly like `pf login --read-only`.

To use another profile, start with `pf -P NAME tui`.

## Read-only profiles in the terminal

When the profile is read-only (or `POCKETFUL_READONLY=1`):

- The header shows a yellow `read-only` badge.
- `b`, `s` and the search shortcuts show a warning instead of opening the ticket.
- Orders (`m`, `x`, `X`) and Portfolio (`x`, `X`, `v`) show "Profile is read-only: nothing was sent" and do nothing. The footer hints say so.
- Looking at everything else works as normal.

## What is not in the terminal

Use the command line for these: creating or modifying GTT, watchlist edits, iceberg and disclosed-quantity orders, the `confirm-above` guard, CSV history, JSON output and scripting.
