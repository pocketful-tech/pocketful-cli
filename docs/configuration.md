# Configuration

`pf` keeps a small amount of state on disk: your profiles, a few settings, the terminal theme and pane sizes, and a search cache. This page says where, and what is in each file.

## Config folder

| Platform | Folder |
| --- | --- |
| Windows | `%APPDATA%\pocketful` |
| macOS | `~/Library/Application Support/pocketful` |
| Linux | `$XDG_CONFIG_HOME/pocketful`, or `~/.config/pocketful` when `XDG_CONFIG_HOME` is not set |
| Any | `POCKETFUL_CONFIG_DIR`, when set, wins over all of the above |

`pf config path` prints the path of `config.json`; `pf config show` prints it with the settings.

| File | What |
| --- | --- |
| `config.json` | Profiles and settings |
| `tui.json` | The full-screen terminal's saved theme |
| `tui-mylist.json` | The terminal's "My list" watchlist tab |
| `tui-layout.json` | The sizes of the terminal's panes (see below) |
| `cache/instruments.json` | Search and symbol look-up cache |

Files are written atomically (to a temporary file, then renamed). On Linux and macOS, `config.json` has mode `0600` and the folder `0700`.

## Profiles

A profile is one saved account. `config.json` holds them all, plus the name of the current one (default `default`).

| Field | Meaning |
| --- | --- |
| `clientId`, `name`, `email` | Who the profile is |
| `deviceId` | A random id created on first use and sent with each request |
| `loggedInAt` | When you signed in (IST) |
| `tokenStore` | `keyring` when the token is in the OS credential store |
| `token` | The token itself, present only when it is kept in this file (see below) |
| `expired` | Set when the server rejected the token; cleared by the next login |
| `readOnly` | The profile refuses every write |

Commands: `pf profile list|use|set|remove`, `pf login -P NAME`, `pf logout`. Names use letters, digits, `-`, `_` and `.`, up to 32 characters. See [Getting started](getting-started.md#several-accounts-profiles). Pick a profile for one command with `-P NAME` or the `POCKETFUL_PROFILE` environment variable.

## Settings

```
pf config show
pf config set <key> <value>
```

| Key | Meaning | Default |
| --- | --- | --- |
| `confirm-above` | Orders worth more than this many rupees always ask on a terminal, even with `--yes`. A number (commas allowed) or `off` | off |
| `api-base` | API address. Must start with `https://` | Pocketful's web gateway |
| `feed-host` | Live market data host | Pocketful's trading host |
| `qr-url` | QR sign-in address. Must start with `wss://` | Pocketful's QR service |

An empty value resets a key: `pf config set confirm-above ""`. You rarely need to touch the last three. The environment variables `POCKETFUL_API_BASE`, `POCKETFUL_FEED_HOST` and `POCKETFUL_QR_URL` override them. `pf api` accepts paths only, so the token cannot be sent to a different host by mistake.

## Where the token is stored

| Platform | Token store |
| --- | --- |
| Windows | Windows Credential Manager (service `pocketful-cli`, account = profile name) |
| macOS | Keychain (service `pocketful-cli`, account = profile name) |
| Linux | `config.json` itself, mode `0600` in a `0700` folder. There is no OS store on Linux |

If the OS store is unavailable or refuses the value (for example a locked-down machine), `pf` falls back to `config.json` and says so after login (`token saved in the config file (mode 0600)`). Set `POCKETFUL_NO_KEYRING=1` to choose the file on purpose (`0`, `false` or empty leave the OS store on). On Windows, the file has no special permissions beyond those of your `%APPDATA%` folder.

`pf logout`, `pf profile remove` and the terminal's "Sign out" command remove the token from wherever it is.

What is **never** stored or logged: passwords, one-time codes and MPINs. Prompts read from the terminal with echo off. Only HTTPS and WSS are used. `--debug` traces hide the token.

To use a session without saving anything, set `POCKETFUL_TOKEN` and `POCKETFUL_CLIENT_ID` (see [Scripting](scripting.md#environment-variables)).

## Search cache

Symbol look-ups and searches are cached in `cache/instruments.json` so repeated commands are fast.

- Valid until the next **08:00 IST** (contracts change daily), then ignored and rebuilt.
- At most 2,000 entries each for resolved symbols and searches; the oldest go first.
- Ignored if the file is damaged, or its expiry looks wrong.
- `POCKETFUL_NO_CACHE=1` turns it off (empty, `0` and `false` leave it on).
- To reset it, delete the file. It is safe to delete at any time.

## Themes file

The full-screen terminal saves your theme choice in `tui.json`:

```json
{
  "theme": "photon-dark"
}
```

Valid names: `photon-dark`, `photon-light`, `midnight`, `ocean`, `forest`, `mono`. An unknown name or a damaged file is ignored. Delete the file to go back to the default. `POCKETFUL_THEME` overrides it for one run. More in the [Terminal guide](terminal.md#themes).

## Pane layout file

The full-screen terminal saves the size of every divider between panes in `tui-layout.json`. Each key is a divider, and each value is the share of the first pane in percent (10 to 90):

```json
{
  "market.main": 40,
  "orders.right": 60
}
```

The file is written when you finish a drag or press a key in divider mode. A divider that is not in the file uses its default. A damaged file is ignored. Delete the file to reset every pane. More in the [Terminal guide](terminal.md#panes).

## Temporary files

QR sign-in writes `pocketful-login-qr.png` to your system temp folder so you can open it if the terminal cannot draw the code. It is deleted when sign-in succeeds.

## Removing everything

1. `pf logout` for each profile (or `pf profile remove NAME`) so the tokens are removed from the OS store.
2. Delete the config folder.
3. Delete the `pf` binary.
