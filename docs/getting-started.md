# Getting started

This page takes you from nothing to a working `pf`.

## 1. Install

### Installer (recommended)

The installers pick the right build for your machine, check its SHA-256 checksum and refuse to install on a mismatch.

```
# Linux / macOS
curl -fsSL https://raw.githubusercontent.com/pocketful-tech/pocketful-cli/production/scripts/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/pocketful-tech/pocketful-cli/production/scripts/install.ps1 | iex
```

| Platform | Installs to | Notes |
| --- | --- | --- |
| Linux, macOS | `~/.local/bin/pf` | Prints a reminder if the folder is not on your `PATH` |
| Windows | `%LOCALAPPDATA%\pf\bin\pf.exe` | Adds the folder to your user `PATH`; open a new terminal afterwards |

At the end, the installer asks **Sign in and open Pocketful CLI now?** Press Enter, and the terminal opens on the sign-in screen: scan the QR code with the Pocketful app, or use your password or an email code, then your MPIN. Set `PF_NO_LAUNCH=1` to skip the question, for example in scripts.

Installer options are environment variables:

| Variable | Meaning |
| --- | --- |
| `PF_VERSION` | Version to install, without the `pf-v` prefix. Default: the latest `pf-v*` release |
| `PF_INSTALL_DIR` | Install folder |
| `PF_REPO` | GitHub repository to download from (default `pocketful-tech/pocketful-cli`) |
| `PF_NO_LAUNCH` | Set it to skip the "sign in now?" question at the end |
| `GITHUB_TOKEN` | Optional. Raises the GitHub API rate limit if the installer gets refused |

### Manual download

1. Download `pf-<version>-<target>.tar.gz` (`.zip` on Windows) and `SHA256SUMS` from the release page.
2. Verify the checksum:

   ```
   sha256sum -c --ignore-missing SHA256SUMS            # Linux
   shasum -a 256 -c --ignore-missing SHA256SUMS        # macOS
   (Get-FileHash pf-<version>-<target>.zip).Hash       # Windows: compare with the line in SHA256SUMS
   ```
3. Unpack it and put `pf` (or `pf.exe`) anywhere on your `PATH`.

Targets: `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-apple-darwin`, `aarch64-apple-darwin`, `universal-apple-darwin`. The Linux builds are static, so they run on any distribution.

### From source

See [Releasing](releasing.md#local-builds) (`cargo build --release`).

Check the install:

```
pf --version
pf doctor        # connectivity, TLS, session, market feed
```

`pf doctor` works before you sign in. The session check fails until you log in; that is expected.

## 2. Sign in

You sign in once. `pf` keeps the session token (see [Configuration](configuration.md#where-the-token-is-stored)) and never stores your password, OTP or MPIN.

| Command | How it works |
| --- | --- |
| `pf login` | Asks for client id or email, then password, then MPIN. Input is hidden |
| `pf login --qr` | Draws a QR code in the terminal. Scan it in the Pocketful app (Profile > Scan QR). You type no password. Waits up to 5 minutes |
| `pf login --otp --id you@mail.com` | Sends a one-time code to your registered email, then asks for the MPIN. Needs the email, not the client id |
| `pf login --from-env` | Reads `POCKETFUL_ID`, `POCKETFUL_PASSWORD` and `POCKETFUL_MPIN`. For servers with no terminal |
| `pf login --id AB1234 --token-stdin` | Reads an existing auth token from standard input. Needs `--id` |
| `pf login --read-only` | Combine with any method above to make the profile refuse every write |
| `pf login --forgot-password` | Emails a password-reset link (asks for your registered email and PAN) |
| `pf login --forgot-mpin` | Verifies your PAN so you can set a new MPIN at the next login. Needs the client id, not the email |
| `pf login --unblock` | Unblocks an account after too many wrong attempts (asks for email and PAN) |

Details worth knowing:

- **First-time MPIN.** If the account has no MPIN yet, `pf login` asks for a new 4-digit MPIN, twice, and sets it.
- **QR sign-in.** The code is drawn on standard error. `pf` also prints the path of a PNG copy in your temp folder (`pocketful-login-qr.png`) and deletes it when done. If your terminal cannot draw the code, open that image instead.
- **Headless login.** `--from-env` needs `POCKETFUL_PASSWORD` and `POCKETFUL_MPIN` in the environment. Prefer `--qr` or `--token-stdin` where you can; environment variables are visible to other processes of the same user.
- **Expired sessions.** Sessions last until the server expires them. Then any command says `Session expired` and `pf login` starts a new one. See [Troubleshooting](troubleshooting.md#session-expired-or-not-logged-in).

Check who you are:

```
pf whoami
```

### Several accounts: profiles

A profile is one saved account. The default profile is called `default`.

```
pf login -P mom                 # sign in as a second account
pf holdings -P mom              # use it for one command
pf profile list                 # see all profiles and their state
pf profile use mom              # make it the default
pf profile set mom --read-only true
pf profile remove mom           # delete it and forget its token
```

You can also pick a profile with `POCKETFUL_PROFILE=mom`. Profile names use letters, digits, `-`, `_` and `.`, up to 32 characters.

### Read-only profiles

A read-only profile can look at everything but cannot send any order, cancel, modify, GTT or watchlist change. It is the safest way to try `pf`, to give an agent access, or to leave a dashboard running.

```
pf login --read-only
pf profile set default --read-only false     # turn it off again
```

`POCKETFUL_READONLY=1` has the same effect for one process, whatever the profile says. `--dry-run` still works on a read-only profile, because it sends nothing. See [Orders and safety](orders-and-safety.md).

## 3. First commands

```
pf summary                        # funds, holdings, positions, working orders
pf market                         # which exchanges are open
pf ltp NIFTY RELIANCE             # last prices
pf quote RELIANCE                 # OHLC, volume, bid/ask
pf search "hdfc bank"             # find an instrument
pf history RELIANCE -i 1d --days 30
pf chain NIFTY --greeks           # option chain with live IV / delta / OI
pf watch NIFTY BANKNIFTY RELIANCE # live ticker, until Ctrl+C
```

Place a first order safely. `--dry-run` shows the exact request and sends nothing:

```
pf buy RELIANCE 1 -p 2400 --dry-run
pf buy RELIANCE 1 -p 2400            # shows LTP, margin, charges, then asks "Send? [y/N]"
```

The default answer is No. Every command takes `--help`; the whole list is in the [CLI reference](cli-reference.md).

## 4. Open the terminal

```
pf          # no arguments, on a terminal: opens the full-screen terminal
pf tui      # the same, explicitly
```

If there is no saved session, the terminal opens a sign-in dialog (QR code, client id + password + MPIN, or email code). When you are in, use `1` to `7` to switch workspaces, `/` to search, `?` for help and `q` to quit. The [Terminal guide](terminal.md) lists every key.

A bare `pf` that is not on a terminal (for example in a pipe), or with `--json`, prints the help text and exits with code 2.

Next: [Terminal guide](terminal.md), [CLI reference](cli-reference.md), [Orders and safety](orders-and-safety.md).
