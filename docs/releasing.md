# Releasing and building (maintainers)

## One-click release

1. Set `version` in `Cargo.toml` and merge it. The binary reports this number (`pf --version`), so bump it first.
2. On GitHub go to **Actions > pf-release > Run workflow**.
   - `version`: leave empty to use the version in `Cargo.toml`. A value such as `0.2.0` or `pf-v0.2.0` is accepted; if it differs from `Cargo.toml`, the workflow warns that the binary will still report the `Cargo.toml` version.
   - `publish`: tick it to also create the GitHub Release `pf-v<version>`. Leave it off to get the archives as workflow artifacts only (a dry run).
3. Wait for the jobs to finish and check the summary.

Pushing a tag named `pf-v<version>` does the same and **always publishes**:

```
git tag pf-v0.2.0
git push origin pf-v0.2.0
```

The workflow file is `.github/workflows/pf-release.yml` at the repository root.

### What the workflow does

| Job | What |
| --- | --- |
| Resolve version | Works out the version and whether to publish. Fails on anything that is not a version like `1.2.3` or `1.2.3-rc.1` |
| Build (one per target) | Installs Rust, runs `cargo test --locked` where the runner can (Windows x64 and ARM64, Linux x64, macOS ARM64), builds with `--locked`, runs `pf --version` and `pf --help` on every binary it can run, packages the archive |
| macOS universal | Joins the two macOS binaries with `lipo` into one universal binary, checks `pf --version`, packages it |
| Checksums and release | Writes `SHA256SUMS` for every archive, uploads it, and (when publishing) runs `gh release create pf-v<version>` with all archives and `SHA256SUMS` attached |

Targets and how they are built:

| Target | Runner | Build |
| --- | --- | --- |
| `x86_64-pc-windows-msvc` | Windows | `cargo build` |
| `aarch64-pc-windows-msvc` | Windows 11 ARM | `cargo build` |
| `x86_64-unknown-linux-musl` | Ubuntu | `cargo-zigbuild`, static. The job fails if the binary is dynamically linked |
| `aarch64-unknown-linux-musl` | Ubuntu | `cargo-zigbuild`, static. Built and packaged; not run or tested in CI |
| `x86_64-apple-darwin` | macOS 14 | `cargo build` with Xcode. Smoke-tested only |
| `aarch64-apple-darwin` | macOS 14 | `cargo build` with Xcode, tested |
| `universal-apple-darwin` | macOS 14 | `lipo` of the two above |

The workflow has no code-signing or notarization step.

### Archives

Each archive is named `pf-<version>-<target>.tar.gz` (`.zip` on Windows) and holds one folder of the same name:

```
pf-0.2.0-x86_64-unknown-linux-musl/
  pf               (pf.exe on Windows)
  README.md
  LICENSE.txt
```

`README.md` is copied from `README.md`. Its links into `docs/` only work when it is read in the repository, not from inside an archive.

`SHA256SUMS` has one line per archive: the hash, two spaces, the file name. The release notes are a fixed line pointing at this README and at `SHA256SUMS`.

## Installers

`scripts/install.sh` (Linux, macOS) and `scripts/install.ps1` (Windows):

1. Work out the target: Linux x64 or ARM64 (musl), macOS (universal), Windows x64 or ARM64 (MSVC). Other systems are refused.
2. Find the latest `pf-v*` release, or use `PF_VERSION`.
3. Download the archive and `SHA256SUMS`, and compare the SHA-256 hash. **A mismatch aborts the install.**
4. Unpack and copy the binary into place (Linux and macOS: `~/.local/bin/pf`; Windows: `%LOCALAPPDATA%\pf\bin\pf.exe`, added to the user `PATH`).

`install.sh` needs `tar`, `uname`, `curl` or `wget`, and one of `sha256sum`, `shasum` or `openssl`. Settings (environment variables): `PF_REPO`, `PF_VERSION`, `PF_INSTALL_DIR`, `GITHUB_TOKEN`. See [Getting started](getting-started.md#1-install).

Archives from the local build scripts (below) are named for the machine's own target, for example `pf-0.1.0-x86_64-pc-windows-gnu.zip`. The installers look for the release targets, so local archives are for testing and manual installs, not for the installers.

### Private repository

The one-line installers download the script from `raw.githubusercontent.com`, which only works for a public repository. For a private repository:

1. Fetch the script with an authenticated tool, or from a clone:

   ```
   gh api repos/pocketful-tech/pocketful-cli/contents/scripts/install.sh \
     -H "Accept: application/vnd.github.raw" > install.sh
   ```
2. Run it with a token that can read the repository's releases. With a token set, the installer downloads release assets through the GitHub API:

   ```
   GITHUB_TOKEN=$(gh auth token) sh install.sh
   ```

   ```powershell
   $env:GITHUB_TOKEN = gh auth token
   .\install.ps1
   ```

Use `PF_REPO` if the repository is not `pocketful-tech/pocketful-cli`. Do not put a token in a shared script or a command history you keep.

## Local builds

Requirements: Rust 1.85 or newer (edition 2024). TLS is rustls with the `ring` provider, so there is no OpenSSL and no C toolchain beyond what `ring` needs.

```
cargo build --release          # target/release/pf (pf.exe on Windows)
cargo test
```

Run these from the repository root. The release profile is size-optimised with full LTO, `panic = "abort"` and stripped symbols.

On Windows without Visual Studio, use the GNU toolchain:

```
rustup override set stable-x86_64-pc-windows-gnu
```

### build-local scripts

```
scripts/build-local.sh                                   # Linux, macOS
powershell -File scripts/build-local.ps1 [-Source <dir>] [-Out <dir>] [-SkipDocker]   # Windows
```

They build every target the machine can, into `dist/<version>/` (ignored by git), as archives plus `SHA256SUMS`:

- the host target (on Windows, the GNU toolchain is chosen automatically when there is no MSVC linker; set `PF_TOOLCHAIN` to choose one);
- `x86_64-unknown-linux-musl`, inside a `rust:alpine` container, when Docker is installed and running (`-SkipDocker` skips it on Windows).

Set `PF_OUT` (shell script) or `-Out` (PowerShell) to write somewhere else. The archive layout is the same as the release one.

## Release checklist

1. `cargo test` passes.
2. `version` in `Cargo.toml` is bumped and merged.
3. Run **pf-release** with `publish` off first if you want to inspect the artifacts.
4. Run it again with `publish` on (or push the `pf-v<version>` tag).
5. On a clean machine, run the installer and then `pf --version` and `pf doctor`.
6. Check that the release's `SHA256SUMS` lists every archive.
