# Troubleshooting

Start with `pf doctor`. It checks four things and exits non-zero if any fail:

| Check | Passes when |
| --- | --- |
| config dir | The [config folder](configuration.md#config-folder) can be created and written |
| api reachable | The API answers (shows how long it took) |
| session | A saved session exists and the server accepts it (shows the client id and profile) |
| market feed | The live feed connects (only checked when the session is valid) |

`pf doctor --debug` shows the HTTP and websocket calls behind each check, with tokens redacted. Before you have signed in, `session` fails; that is expected.

## Session expired or not logged in

| You see | Meaning | Fix |
| --- | --- | --- |
| `Not logged in` (`MissingSession`) | The profile has no saved token | `pf login` (or `pf login -P NAME` for another profile) |
| `Session expired` (`SessionExpired`) | The server rejected the token (it expired or you signed in elsewhere) | `pf login` |
| `POCKETFUL_TOKEN needs POCKETFUL_CLIENT_ID` | You set the token variable without the client id | Set both, or neither |

`pf profile list` shows each profile as `signed in`, `expired` or `signed out`. `pf whoami` checks the current one against the server. After signing in again, nothing else needs to change. In the full-screen terminal a sign-in dialog opens by itself at start-up; if the session expires while the terminal is open, use search (`/`) and run "Reload session"; with no valid session it opens the sign-in dialog.

Sign-in problems:

| You see | Fix |
| --- | --- |
| Account blocked (code 49001) | `pf login --unblock` (needs your registered email and PAN) |
| `Password expired` | `pf login --forgot-password`, then sign in with the new password |
| Forgot the MPIN | `pf login --forgot-mpin`, then `pf login` sets a new one |
| `No active Pocketful account for ...` | Check the id or email. Sign up in the Pocketful app first |
| `--otp signs in with your registered email` | Use `pf login --otp --id you@example.com` |
| `Password needed` when not on a terminal | Use `--qr`, `--from-env` or `--token-stdin` |
| The QR code expired | Run `pf login --qr` again (codes last up to 5 minutes; the terminal's sign-in refreshes them with `r`) |
| QR does not draw | Open the PNG whose path is printed (`pocketful-login-qr.png` in your temp folder), or enlarge the window |
| `This QR belongs to a guest account` | A guest account cannot trade. Scan with a full account |

## Read-only refusal

```
error: Profile 'default' is read-only: nothing was sent
hint: pf profile set default --read-only false (or unset POCKETFUL_READONLY)
```

The profile was made read-only (`pf login --read-only` or `pf profile set`), or `POCKETFUL_READONLY` is set in your environment. This is on purpose. To allow writes: `pf profile set default --read-only false`, and `unset POCKETFUL_READONLY` (PowerShell: `Remove-Item Env:POCKETFUL_READONLY`). `--dry-run` works on a read-only profile. In the terminal, a yellow `read-only` badge shows in the header. See [Orders and safety](orders-and-safety.md#read-only-profiles).

## Confirmation required

`Not sent: ...` with `ConfirmationRequired` means a write ran with no terminal and no `--yes`, or the order is worth more than your `confirm-above` limit and there is no terminal to ask on. Add `--yes` (after previewing with `--dry-run`), run it on a terminal, or raise the limit with `pf config set confirm-above <rupees>`.

## Outcome unknown

`OutcomeUnknown` ("the request may or may not have been applied") means a write timed out, lost its connection, or got a 5xx answer. **Do not run the command again yet.** Check what happened:

```
pf orders
pf order <ID>
pf positions
```

If the order is there, it went through. If it is not, place it again. `pf` never retries a write on its own, so that you cannot end up with two orders. The terminal shows the same warning and tells you to check Orders (`5`, then `r`).

## Orders and symbols

| You see | Meaning |
| --- | --- |
| `ValidationError` (exit code 2) | The order failed a [pre-trade check](orders-and-safety.md#pre-trade-checks): lot size, tick size, trigger side, and so on. Nothing was sent. The message says which |
| `... is an index and cannot be traded` | Indices can be quoted and charted, not traded. Trade a future, an option or an ETF |
| Symbol not found | Try `pf search <text>` and use the exact trading symbol, or `EXCHANGE:SYMBOL`, or `NSE:#<token>` |
| The wrong contract came back for today | The search cache refreshes at 08:00 IST. Set `POCKETFUL_NO_CACHE=1` once to bypass it, or delete `cache/instruments.json` |
| Order goes as AMO unexpectedly | The exchange is closed or on holiday. `pf market` shows it. Force regular routing with `--amo no` |
| `Order rejected: ...` | The exchange or risk system refused it. The reason is shown. `pf order <ID>` shows it again |
| `NotModifiable` | The order is no longer working |

## Network problems

- `NetworkError` or `Timeout`: check your connection, then `pf doctor`. Raise the wait with `--timeout 60`. A flaky read is retried once automatically.
- Corporate proxies or firewalls must allow HTTPS and secure websockets (WSS) to Pocketful. `pf` only uses HTTPS and WSS.
- Feed shows `offline` in the terminal, or `pf quote` and `pf watch` hang: the live feed is not connecting. Run `pf doctor` (see the `market feed` line) and `pf doctor --debug`.
- In the terminal, a chart or option chain that fails shows the reason on screen: `R` reloads the chart, `r` reloads the chain, `u` picks another underlying.

## The terminal looks wrong

The full-screen terminal draws with Unicode characters (block elements such as `█` and `▀`, box-drawing lines, braille spinner dots, `●`, `▌`) and 24-bit ("truecolor") colours.

| Problem | Fix |
| --- | --- |
| Boxes, bars or the QR code show as `?` or gaps | Use a terminal font that has box-drawing and block characters (any modern monospace font, for example the ones shipped with Windows Terminal, macOS Terminal or your Linux terminal). Make sure the terminal is set to UTF-8 |
| Colours look flat or wrong | Your terminal may not support truecolor. `pf` then gets the nearest 256-colour match. Use a truecolor terminal if you can; many set `COLORTERM=truecolor`. Inside `tmux`, enable RGB passthrough for your terminal |
| Light theme is unreadable on a light terminal, or the reverse | Press `T` and pick a theme that fits (`photon-light` for light backgrounds) |
| You want no colour | `POCKETFUL_THEME=mono pf` (or pick `mono` with `T`). Note that `--no-color` and `NO_COLOR` only select `mono` when no theme is saved or set; a saved theme wins. For the command-line tables, `--no-color` and `NO_COLOR` always work |
| Screen reader or monochrome terminal | Use `mono`; it uses only bold and reverse |
| Text selection does not work | Mouse capture is on. Hold `Shift` (in most terminals) while selecting |
| Window too small | Chart needs about 44 x 11, the order ticket 72 x 24. 80 x 24 is enough for everything else. A message asks you to enlarge the window |
| Terminal left in a strange state after a crash | Run `reset` (Linux, macOS), or close the tab |

## Windows notes

- Use **Windows Terminal** (or another modern terminal) for the full-screen terminal. `pf` turns on ANSI colour support for the command-line output automatically.
- The installer adds `%LOCALAPPDATA%\pf\bin` to your user `PATH`. Open a **new** terminal window afterwards. If `pf` is still not found, check that folder.
- Re-installing while `pf.exe` is running fails with "could not write ... (is pf running?)". Close `pf` (including the terminal) and try again.
- `irm ... | iex` needs PowerShell to be allowed to run web requests; if your policy blocks it, download `install.ps1` first and run it with `powershell -ExecutionPolicy Bypass -File install.ps1`.
- The token is stored in the Windows Credential Manager under `pocketful-cli`. You can see (and delete) it there.
- When you redirect output to a file in Windows PowerShell 5.1, use `Out-File -Encoding utf8` rather than `>`, which writes UTF-16. See [Scripting](scripting.md#powershell).
- In `cmd.exe` or PowerShell, set a variable for one session with `$env:POCKETFUL_PROFILE = "mom"` (PowerShell) or `set POCKETFUL_PROFILE=mom` (`cmd`).

## Linux notes

- There is **no keyring integration on Linux**. The token is saved in `config.json` with mode `0600` in a `0700` folder (`~/.config/pocketful`). It is as private as your home folder. To keep no token at all, use `POCKETFUL_TOKEN` and `POCKETFUL_CLIENT_ID`, or sign in each time. `POCKETFUL_NO_KEYRING` makes no difference there.
- The Linux builds are static (musl) and need no libraries, so they run on any distribution.
- On a headless server use `pf login --qr` from an SSH terminal (scan with your phone), `--from-env`, or `--token-stdin`.

## macOS notes

- The token is stored in the Keychain under `pocketful-cli`. If the Keychain prompts for access, allow it; if it is unavailable, `pf` falls back to the config file.

## Still stuck

Run the failing command with `--debug` and read standard error (tokens are hidden), or `pf --json <command>` to get the exact error type, message and hint. Include `pf --version` and `pf doctor` output when you report a problem, and remove any client ids you do not want to share.
