# Security policy

Pocketful CLI handles broker sessions and can place real orders, so security reports are taken seriously.

## Reporting a vulnerability

**Do not open a public issue.** Report privately through GitHub: [Report a vulnerability](https://github.com/pocketful-tech/pocketful-cli/security/advisories/new).

Include:

- what the problem is and what an attacker could do with it,
- the steps to reproduce it, with the `pf --version`, OS and terminal,
- any proof of concept, with real tokens, client ids and account details removed.

We aim to acknowledge a report within 3 working days and to agree on a fix and disclosure date with you. Please give us a reasonable time to release a fix before you disclose anything publicly.

## Supported versions

Security fixes go into the latest release. Update with the installer in the [README](README.md#install).

## In scope

- Leaks of session tokens, passwords, MPINs or OTPs: in output, logs, files, crash messages or the terminal screen.
- Ways around the write gate: an order, modify, cancel or other write sent without the confirmation, `--yes`, or despite a read-only profile or `--dry-run`.
- A write sent twice through retries.
- Unsafe token storage or file permissions in the config folder.
- Installer problems, such as a checksum check that can be skipped.
- TLS or certificate validation problems.

## Out of scope

- The Pocketful servers, web app and mobile apps. Report those to Pocketful directly.
- Attacks that need control of your user account or machine.
- Losses from trading decisions or market moves.

## How Pocketful CLI protects you

- The session token is kept in the Windows Credential Manager or the macOS Keychain where available. Otherwise it is kept in a config file readable only by your user (mode `0600`). See [Configuration](docs/configuration.md).
- Read-only profiles refuse every write, and writes are never retried.
- There is no telemetry. `pf` talks only to the Pocketful API and market feed.
- Release archives are published with `SHA256SUMS`, and the installers refuse a download whose hash does not match.
