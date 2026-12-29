# Pocketful CLI documentation

Pocketful CLI (`pf`) is a single-binary command-line client and full-screen trading terminal for Pocketful. This folder is the full manual. The [project README](../README.md) is the short version.

## Start here

| If you want to... | Read |
| --- | --- |
| Install `pf`, sign in, run your first commands | [Getting started](getting-started.md) |
| Use the full-screen terminal (keys, workspaces, panes, order ticket, themes) | [Terminal guide](terminal.md) |
| Look up a command or a flag | [CLI reference](cli-reference.md) |
| Understand how orders are protected | [Orders and safety](orders-and-safety.md) |
| Use `pf` from scripts, cron or an AI agent | [Scripting](scripting.md) |
| Find config files, profiles and settings | [Configuration](configuration.md) |
| Fix a problem | [Troubleshooting](troubleshooting.md) |
| Build and publish a release (maintainers) | [Releasing](releasing.md) |

## A quick look

```
pf login        # once
pf              # opens the full-screen terminal
pf summary      # or stay on the command line
```

The terminal has seven workspaces: Overview, Market, Chart, Option chain, Portfolio, Orders and IPO. Each is a board of resizable panes.

![Market, Chart, Option chain and Portfolio screens](assets/screens-1.png)

![Orders, Order ticket and Search screens](assets/screens-2.png)

![Help and Theme picker](assets/screens-3.png)

The screenshots show a read-only profile (note the `read-only` badge in the header).

## Related files

| File | What |
| --- | --- |
| [SKILL.md](../SKILL.md) | Short guide for AI agents that call `pf` |
| [Protocol notes](../../docs/broker/01-auth-and-http.md) | How the broker API behaves (`01`, `02`, `03` in `docs/broker/`) |
