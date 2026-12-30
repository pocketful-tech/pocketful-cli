# The full-screen terminal

`pf` (with no arguments, on a terminal) or `pf tui` opens a full-screen trading terminal: an overview, watchlists, charts, option chains, portfolio, orders and IPOs in one window, with live prices. It is part of the same binary; there is nothing else to install.

![Market and Chart workspaces](assets/screens-1.png)

The screenshots on this page are from an older version, before the workspaces became boards of panes.

Quick help is always one key away: press `?` for the key list of the screen you are on.

## Layout

```
 pf  1 Overview  2 Market  3 Chart  4 Option chain  5 Portfolio  6 Orders  7 IPO   ● live  NSE open  14:42 IST  ₹1,25,000 avail  up 3m  NAME · AB1234   <- header
 ...the current workspace, a board of panes...                                                                                                       <- body
 Tab pane  ↑↓ move  Enter chart  ...keys of the focused pane...  z zoom  = resize          / search  ? help  q quit                                     <- footer
```

| Part | What it shows |
| --- | --- |
| Header, left | The `pf` badge and seven workspace tabs. The active tab is highlighted. Click a tab, or press `1` to `7`. On narrow windows the labels get shorter |
| Header, right | A spinner while data loads; the feed state; NSE market status; the clock in IST; available funds; how long the terminal has been open (`up 3m`); your name and client id; a yellow `read-only` badge on read-only profiles (`RO` when narrow) |
| Feed state | `● live` (green), `● live · idle 4m` (connected, but no prices for over 10 seconds: market closed or quiet), `● connecting`, `● offline` (red), `○ no feed` (not signed in) |
| NSE status | `NSE open`, `NSE pre-open`, `NSE closed` or `NSE holiday` |
| Narrow windows | Items drop in this order: uptime, funds, the account, the market status, the clock. The feed state and the read-only badge stay longest |
| Body | One workspace at a time (below). Each is a board of resizable panes |
| Footer | The keys of the focused pane, then `/ search`, `t theme` and `1-7 workspaces` when there is room, and always `? help` and `q quit` |
| Toasts | Short messages at the bottom right: info, success (`✓`), warning (`!`) and error (`✗`). Up to four at once; they fade after 5 seconds (errors after 9) |

Dialogs (search, help, order ticket, confirmations, sign-in) open on top of the workspace and take every key until you close them with `Esc`.

## Keys that work everywhere

| Key | Action |
| --- | --- |
| `1` to `7` | Overview, Market, Chart, Option chain, Portfolio, Orders, IPO |
| `Tab` / `Shift-Tab` | Focus the next / previous pane (see [Panes](#panes)). Where a workspace shows a single pane (Chart or Option chain on a narrow window or with charts off), it switches to the next / previous workspace instead |
| `z` | Zoom the focused pane; `Esc` or `z` again restores it |
| `=` | Resize mode for the dividers |
| `/` or `Ctrl-K` | Search instruments and commands |
| `b` / `s` | Buy / sell the selected instrument (opens the order ticket) |
| `c` | Open the selected instrument in Chart |
| `o` | Open the selected instrument's option chain |
| `t` or `T` | Theme picker |
| `L` (Shift-L) | Sign out of this profile (asks first). When signed out, opens the sign-in screen |
| `?` | Help for the focused pane |
| `q` | Quit |
| `Ctrl-C` | Quit, from anywhere (even inside a dialog or a text field) |
| `Esc` | Close the dialog; leave zoom; clear the crosshair on a chart |

"Selected instrument" means the row under the cursor: a watchlist row, the chart symbol, the chain strike and side, a position or holding, a GTT or an order. While a text field is open (for example the `a` prompt on Market), keys go to the field first, so `q` types a `q`. Press `Esc` to leave the field.

Some panes use `b`, `s`, `c` or `o` themselves; the pane wins. For example `r` is "refresh" on most panes but "RSI" on a full chart (reload the chart with `R`).

## Panes

Every workspace is a board of panes. You can focus, zoom and resize them, and the sizes are remembered.

| To do this | Do this |
| --- | --- |
| Focus a pane | `Tab` / `Shift-Tab`, or click it. The focused pane has the bright border, and the footer shows its keys |
| Zoom the focused pane | `z`. It fills the workspace. `Esc` or `z` again puts it back |
| Resize with the keyboard | `=` starts divider mode. `Left` `Right` (or `h` `l`) move a side-by-side divider; `Up` `Down` (or `k` `j`) move a stacked divider. Each press moves it 5 percent. `Tab` / `Shift-Tab` picks the next / previous divider (it is drawn in the accent colour). `0` resets it to the default. `Esc`, `Enter` or `=` ends the mode |
| Resize with the mouse | Drag a divider: press on the border between two panes, move, release. A pane never gets smaller than 6 cells or 10 percent |
| Keep the layout | Nothing to do. Sizes are saved when you release the mouse or press a key, in `tui-layout.json` in the [config folder](configuration.md#config-folder), and used next time. Delete the file to go back to the defaults |

Divider mode takes every key until it ends, so `q` does not quit while you are in it. Dividers cannot be dragged while a pane is zoomed. Panes that do not fit are hidden on small windows; the sizes you set are kept.

## Overview (1)

A summary of the account on one screen. It opens first.

| Part | What it shows |
| --- | --- |
| Cards | Portfolio value (and invested), Day P&L, Total P&L, Available funds (and margin used). Hidden when the window is under 20 rows |
| Positions | Today's positions with live P&L |
| Holdings | Your demat holdings with P&L |
| Indices | The built-in indices with live prices |
| Nifty 50 movers | Top gainers and losers of the Nifty 50, from the broker's screener, re-ranked with live ticks. Refreshed every two minutes |
| Account strip | Counts: positions (and how many are open), open orders, holdings, GTT |

Panes in focus order: Positions, Holdings, Indices, Movers. The data reloads every 30 seconds.

| Key | Action |
| --- | --- |
| `Tab` / `Shift-Tab` | Next / previous pane |
| `Up` `Down` or `k` `j` | Move. `PgUp` `PgDn` jump 10 rows; `Home` `g` / `End` `G` first / last |
| `Left` `Right` or `h` `l` | In Movers: gainers / losers |
| `Enter` | Open the selected instrument in Chart |
| `r` | Refresh |
| `z`, `=` | Zoom, resize |

When you are signed out, `Enter` opens the sign-in dialog.

## Market (2)

A trading board built around the watchlist. A strip on top shows each exchange's status (for example `NSE open till 15:40`).

| Pane | What it shows |
| --- | --- |
| Watchlist | The lists as tabs, with last price, change and, as the pane gets wider, volume, a `TREND` sparkline, high and low |
| Chart | A small chart that follows the selected row |
| Quote & depth | A compact quote (open, high, low, previous close) and the five-level depth ladder |
| Open orders | Your open orders. `f` switches between this symbol and all symbols |

The board needs about 70 columns. On a narrower window only the watchlist shows. The panes are in the order above for `Tab`.

| Key | Action |
| --- | --- |
| `Tab` / `Shift-Tab` | Next / previous pane |
| `Up` `Down` or `k` `j` | Move. `PgUp` `PgDn` page; `Home` `g` / `End` `G` first / last |
| `Left` `Right`, `[` `]`, `h` `l` | Previous / next list. While the chart has focus, `h` `l` scroll the chart instead |
| `Enter` | Open the selected instrument in Chart (in the Open orders pane: go to Orders) |
| `a` | Add a symbol to **My list**: type it (for example `INFY`) and press `Enter` |
| `d` or `Delete` | Remove the selected row from My list |
| `r` | Reload watchlists, indices, market status and open orders |
| `b` `s` `c` `o` | Trade, chart or chain the selected row |

Keys of the focused pane:

- **Chart:** `i` `,` `.` interval, `v` volume, `+` `-` zoom, `h` `l` scroll.
- **Quote & depth:** `Up` `Down` change the symbol; `Enter` opens Chart.
- **Open orders:** `Up` `Down` scroll, `f` this symbol or all, `Enter` opens Orders.

Lists:

- **Indices** is built in: Nifty 50, Nifty Bank, Nifty Fin Service, Nifty Midcap Select, Sensex, Bankex, India VIX.
- **My list** is yours. Add with `a` (or pick an instrument in search), remove with `d`. It is saved in `tui-mylist.json` in the [config folder](configuration.md#config-folder) and comes back next time.
- Your Pocketful watchlists appear as further tabs. They are read-only in the terminal; change them with `pf watchlist add|remove` (see the [CLI reference](cli-reference.md#watchlists)).

Prices flash briefly on each tick. Indices have no market depth.

## Chart (3)

Candlesticks with volume, optional indicators, a crosshair with an OHLCV readout, and live updates from the feed. It opens with NIFTY on first use; press `Enter` on any row elsewhere to chart that instrument.

From about 110 columns a **Quote** pane sits at the right of the chart: last price, change, open, high, low, previous close, volume, bid and ask. `Tab` moves focus between the chart and the quote. The chart keys work while the chart has focus. Below 110 columns only the chart shows.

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

`=` is not a zoom key any more: it starts divider mode. Use `+` and `-` to zoom the chart.

Intervals and how much history the first load fetches:

| Interval | `1m` | `3m` | `5m` | `15m` | `30m` | `1h` | `4h` | `1D` | `1W` | `1M` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Days of history | 5 | 15 | 30 | 90 | 180 | 365 | 730 | 1095 | 1825 | 3650 |

Scroll or zoom back to the oldest bar (`Home`, `PgUp`, `Shift-←`, mouse wheel) and older history loads automatically, one window at a time, until the panel says `start of history`. The view stays on the same candles while older ones are added.

Live ticks update the last candle. Intraday intervals start a new candle at each boundary (aligned to 09:15 IST on NSE, BSE, NFO and BFO); `1D`, `1W` and `1M` start a new candle on a new trading day, week or month.

The default is `1D`. A chart needs at least about 44 x 11 characters; smaller windows show a message asking you to enlarge the window.

The charts embedded in Market and Option chain are smaller: they take the interval, volume, zoom and scroll keys only (`i` `,` `.` `v` `+` `-` `h` `l`).

## Option chain (4)

![Option chain and search](assets/screens-2.png)

Mirrored calls and puts around the strike column, with open-interest bars, the spot price as a divider line, and a header with the spot, the day's change, days to expiry, PCR, max pain, ATM strike and lot size. Expiries are tabs across the top. It opens with NIFTY.

From about 120 columns two charts show at the right: the **underlying** on top and the **selected leg** (the call or put under the cursor) below. They follow the cursor. `C` turns the charts on or off (on a window of 70 columns or more you can force them on).

| Key | Action |
| --- | --- |
| `Tab` / `Shift-Tab` | Next / previous pane: chain, underlying chart, leg chart (when the charts show) |
| `Up` `Down` or `k` `j` | Move between strikes. `PgUp` `PgDn` page; `Home` / `End` first / last strike |
| `Left` `Right` or `h` `l` | Select the call side / the put side |
| `p` | Swap between call and put |
| `[` `]` | Previous / next expiry |
| `g` | Greeks on or off (live IV and delta) |
| `a` | Jump to the at-the-money strike |
| `u` | Type another underlying (`NIFTY`, `BANKNIFTY`, `RELIANCE`, `MCX:CRUDEOIL` ...) and press `Enter` |
| `C` | Charts on or off |
| `r` | Reload |
| `Enter` | Buy ticket for the selected contract |
| `s` | Sell ticket for the selected contract |
| `c` | Chart the selected contract |

When a chart pane has focus it takes the chart keys (interval, zoom, scroll). `u`, `C` and `[` `]` still work there.

Live prices are subscribed only for the strikes you can see, so scrolling stays light.

## Portfolio (5)

A summary strip (invested, current value, day P&L, total P&L) over four panes: Positions, Holdings, Funds and Exposure. It reloads every 30 seconds while on screen, and straight away when a position or trade update arrives.

| Pane | What it shows |
| --- | --- |
| Positions | Today's positions with MTM. Rows can be grouped by product |
| Holdings | Demat holdings with P&L |
| Funds | A grid of what is available and what is used |
| Exposure | Margin used against free margin, with a bar |

| Key | Action |
| --- | --- |
| `Tab` / `Shift-Tab`, `[` `]` | Next / previous pane |
| `Up` `Down` or `k` `j` | Move (in Funds: scroll). `PgUp` `PgDn` page; `Home` `g` / `End` `G` first / last |
| `Enter` | (Positions, Holdings) Chart the selected row |
| `r` | Refresh |
| `x` | (Positions) Exit the selected position at market, after a confirmation |
| `X` | (Positions) Exit **all** open positions at market, after a danger confirmation |
| `v` | (Positions) Convert the selected position to its other product (MIS to CNC or NRML, otherwise to MIS). Whole position; no order is placed |
| `u` | (Positions) Group positions by product, or ungroup |
| `o` | (Holdings) Cycle the sort: value, P&L, day change, name |

A short CNC position cannot be squared off or converted here. On a read-only profile `x`, `X` and `v` show a warning and do nothing.

## Orders (6)

Three panes: **Orders** (left), **GTT** (top right) and **Price alerts** (bottom right). The Orders pane has the tabs **Open**, **Executed**, **All** and **Trades**, and a detail strip for the selected row, including its status timeline and rejection reason. Data reloads every 15 seconds while on screen; live order and trade pushes update rows at once and raise a toast (for example when an order fills or is rejected).

Orders pane:

| Key | Action |
| --- | --- |
| `Tab` / `Shift-Tab` | Next / previous pane |
| `[` `]`, `Left` `Right`, `h` `l` | Switch tab |
| `Up` `Down` or `k` `j` | Move. `PgUp` `PgDn` page; `Home` `g` / `End` `G` first / last |
| `Enter` | Show or hide the detail pane. While it has focus, `j` `k` `PgUp` `PgDn` scroll it and `Esc` or `Enter` returns |
| `m` | Modify the selected open order (opens the ticket in modify mode) |
| `x` | Cancel the selected open order |
| `X` | Cancel **all** open orders (danger confirmation) |
| `c` | Chart the selected order's instrument |
| `r` | Refresh |

GTT pane:

| Key | Action |
| --- | --- |
| `Up` `Down` or `k` `j` | Move. `PgUp` `PgDn` page; `Home` `g` / `End` `G` first / last |
| `Enter` | Show or hide the detail. While it shows, `j` `k` scroll it and `Esc` or `Enter` returns |
| `m` | Modify the selected GTT: a small form for quantity and prices (`Tab` moves between fields, `Enter` reviews, `Esc` closes), then a confirmation |
| `x` | Cancel the selected GTT, after a confirmation |
| `c` | Chart the GTT's instrument |
| `r` | Refresh |

Price alerts pane:

| Key | Action |
| --- | --- |
| `Up` `Down` or `k` `j` | Move. `PgUp` `PgDn` page; `Home` `g` / `End` `G` first / last |
| `p` | Pause the selected alert, or resume it if it is paused. Asks first |
| `d` | Delete the selected alert. Asks first (danger confirmation) |
| `r` | Refresh |

Only open orders can be modified or cancelled. Bracket and cover orders may square off related positions when cancelled; the confirmation says so. Creating a GTT or an alert is not available in the terminal; use `pf gtt create` (see the [CLI reference](cli-reference.md#gtt)). Alerts can be listed with `pf alerts` (see the [CLI reference](cli-reference.md#price-alerts-and-ipos)). On a read-only profile the order, GTT and alert actions show a warning and do nothing.

## IPO (7)

A read-only view of IPOs. Nothing here applies for, changes or cancels a bid. Two panes: the **issue list** (top) and **My applications** (bottom). It loads when you open the workspace and refreshes every minute.

| Key | Action |
| --- | --- |
| `Tab` / `Shift-Tab` | Next / previous pane |
| `[` `]` | (Issue list) Switch section: All, Open, Upcoming, Closed, Listed |
| `Up` `Down` or `k` `j` | Move. `PgUp` `PgDn` page; `Home` `g` / `End` `G` first / last |
| `Enter` | Open the detail of the selected row in a dialog |
| `r` | Refresh |

In the detail dialog, `j` `k` `PgUp` `PgDn` scroll, `o` opens the prospectus in your browser (when the issue has a link), and `Esc`, `Enter` or `q` closes it. The same data is available from the command line: `pf ipo` (see the [CLI reference](cli-reference.md#price-alerts-and-ipos)).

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
| Go to Overview / Market / Chart / Option chain / Portfolio / Orders / IPO | Switch workspace |
| Theme: `<name>` | Set and save a theme |
| Choose theme... | Open the theme picker (`t`) |
| Reload session | Re-check the saved session and restart the live feed |
| Sign out (`L`) | Ask, then forget the saved token (same as `pf logout`). Allowed on read-only profiles |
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
| Every workspace | Click a pane to focus it. Drag a divider between panes to resize it (see [Panes](#panes)) |
| Header | Click a tab |
| Overview | Click a row; wheel moves the pane under the pointer |
| Market | Click a row, a list tab or a pane; wheel scrolls the list, the chart or the orders |
| Chart | Click or drag to place the crosshair; click an interval chip; wheel zooms; `Shift`+wheel pans |
| Option chain | Click an expiry tab or a strike row (left of the strike picks calls, right picks puts); wheel scrolls |
| Portfolio | Click a row; wheel moves the pane under the pointer |
| Orders | Click a tab or a row in any of the three panes (click the selected row again for details); wheel moves or scrolls the detail |
| IPO | Click a section chip or a row; wheel moves the pane under the pointer |
| Search, themes | Wheel moves the highlight |

## Window size

An 80 x 24 window is enough for every screen. Bigger is better: the screenshots are 160 x 45. Layouts adapt:

- Market shows the full board (list, chart, quote and depth, open orders) from about 70 columns; narrower, only the watchlist.
- Overview hides the cards below 20 rows.
- Portfolio shrinks its summary strip to one line below 16 rows.
- Chart shows the Quote pane from about 110 columns.
- Option chain shows the two charts from about 120 columns.
- A chart needs about 44 x 11.
- The order ticket is 72 x 24 and drops its right-hand panel when narrow.
- The QR sign-in needs room for the code; if the window is too small it says so and shows the path of a PNG you can open instead.

## Sign-in inside the terminal

With no saved session for the profile, the sign-in screen opens. It has two sides, and whichever you finish first signs you in and opens the terminal:

- **Left: QR code.** It loads by itself. Scan it with the Pocketful app and approve; no password is needed. It refreshes every minute. `Ctrl-N` asks for a new one. If the window is too small for the code, the screen says how big it must be and saves the code as an image you can scan instead.
- **Right: form.** **Password** (client id or email, then password) or **Email code** (a one-time code sent to your registered email). Both then ask for your MPIN, or for a new MPIN if the account needs one. Shift-Tab to the method switch and use the arrow keys, or click it.

| Key | Action |
| --- | --- |
| `Tab` / `Shift-Tab` | Next / previous field |
| `Enter` | Next field, or continue |
| `Esc` | One step back (from MPIN to the first step) |
| `Ctrl-R` | Tick **Read-only**: the profile is saved read-only, exactly like `pf login --read-only` |
| `Ctrl-N` | New QR code |
| `Ctrl-C` | Quit |

Typed secrets are masked and wiped after they are sent. Only the session token is saved.

To use another profile, start with `pf -P NAME tui`.

## Read-only profiles in the terminal

When the profile is read-only (or `POCKETFUL_READONLY=1`):

- The header shows a yellow `read-only` badge.
- `b`, `s` and the search shortcuts show a warning instead of opening the ticket.
- Orders (`m`, `x`, `X`), GTT (`m`, `x`), alerts (`p`, `d`) and Portfolio (`x`, `X`, `v`) show a read-only warning and do nothing. The footer hints say so.
- Looking at everything else works as normal.

## What is not in the terminal

Use the command line for these: creating GTT or price alerts, watchlist edits, iceberg and disclosed-quantity orders, the `confirm-above` guard, CSV history, JSON output and scripting.
