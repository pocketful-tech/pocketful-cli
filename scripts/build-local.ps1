<#
Build release archives for whatever this Windows machine can build, into dist/<version>/.
  - the host Windows target (GNU toolchain is used automatically when no MSVC linker is installed)
  - x86_64-unknown-linux-musl, when Docker is running (built inside a rust:alpine container)
Usage: powershell -File scripts/build-local.ps1 [-Source <crate dir>] [-Out <dist dir>] [-SkipDocker]
#>
param(
  [string]$Source = (Split-Path -Parent $PSScriptRoot),
  [string]$Out = '',
  [switch]$SkipDocker
)
$ErrorActionPreference = 'Stop'
$Source = (Resolve-Path $Source).Path
$cargoToml = Get-Content (Join-Path $Source 'Cargo.toml') -Raw
if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') { throw 'version not found in Cargo.toml' }
$version = $Matches[1]
if (-not $Out) { $Out = Join-Path (Split-Path -Parent $PSScriptRoot) "dist\$version" }
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$stageRoot = Join-Path ([IO.Path]::GetTempPath()) ("pf-stage-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $stageRoot | Out-Null

function Pack($target, $binPath, $isWindows) {
  $name = "pf-$version-$target"
  $stage = Join-Path $stageRoot $name
  New-Item -ItemType Directory -Path $stage | Out-Null
  Copy-Item $binPath $stage
  Copy-Item (Join-Path $Source 'README.md') $stage
  "pf $version`nPrivate software, all rights reserved (see Cargo.toml: license = `"UNLICENSED`").`n" | Set-Content -NoNewline -Encoding ascii (Join-Path $stage 'LICENSE.txt')
  if ($isWindows) {
    $dest = Join-Path $Out "$name.zip"
    if (Test-Path $dest) { Remove-Item $dest }
    Compress-Archive -Path $stage -DestinationPath $dest
  } else {
    $dest = Join-Path $Out "$name.tar.gz"
    tar -C $stageRoot -czf $dest $name
    if ($LASTEXITCODE -ne 0) { throw 'tar failed' }
  }
  Write-Host "  -> $dest"
}

# ---- host Windows build ----
$toolchain = $env:PF_TOOLCHAIN
if (-not $toolchain) {
  $lk = Get-Command link.exe -ErrorAction SilentlyContinue | Select-Object -First 1
  $hasLink = $null -ne $lk -and $lk.Source -match 'Visual Studio|MSVC|Microsoft'
  $installed = (rustup toolchain list) -join "`n"
  if (-not $hasLink -and $installed -match 'stable-x86_64-pc-windows-gnu') { $toolchain = 'stable-x86_64-pc-windows-gnu' }
}
$plus = @(); if ($toolchain) { $plus = @("+$toolchain") }
$hostTriple = ((& cargo @plus -vV) | Where-Object { $_ -like 'host:*' }) -replace 'host:\s*', ''
Write-Host "Building $hostTriple ($version) ..."
Push-Location $Source
try {
  & cargo @plus build --release --locked
  if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
  $tdir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Source 'target' }
  $exe = Join-Path $tdir 'release\pf.exe'
  & $exe --version
  Pack $hostTriple $exe $true
} finally { Pop-Location }

# ---- Linux musl via Docker ----
if (-not $SkipDocker -and (Get-Command docker -ErrorAction SilentlyContinue)) {
  cmd /c 'docker info >nul 2>&1'
  if ($LASTEXITCODE -eq 0) {
    Write-Host 'Docker is running: building x86_64-unknown-linux-musl ...'
    $outLinux = Join-Path $stageRoot 'linux-out'
    New-Item -ItemType Directory -Path $outLinux | Out-Null
    # Copy sources into the container (read-only mount) and keep target/ in a named volume for fast rebuilds.
    docker run --rm -v "${Source}:/src:ro" -v "${outLinux}:/out" -v pf-cargo-registry:/usr/local/cargo/registry -v pf-target-musl:/build-target `
      -e CARGO_TARGET_DIR=/build-target rust:alpine sh -c "mkdir -p /work && cp -r /src/Cargo.toml /src/Cargo.lock /src/src /work/ && cd /work && export CARGO_TARGET_DIR=/build-target && apk add --no-cache build-base >/dev/null && cargo build --release --locked --target x86_64-unknown-linux-musl && cp /build-target/x86_64-unknown-linux-musl/release/pf /out/pf && /out/pf --version"
    if ($LASTEXITCODE -ne 0) { throw 'docker build failed' }
    Pack 'x86_64-unknown-linux-musl' (Join-Path $outLinux 'pf') $false
  } else {
    Write-Host 'Docker is installed but not running: skipping the Linux build (start Docker Desktop and re-run).'
  }
} else {
  Write-Host 'Docker not available: skipping the Linux build.'
}

# ---- checksums ----
$lines = Get-ChildItem $Out -File | Where-Object { $_.Name -match '^pf-.*\.(zip|tar\.gz)$' } | Sort-Object Name | ForEach-Object {
  '{0}  {1}' -f (Get-FileHash -Algorithm SHA256 $_.FullName).Hash.ToLower(), $_.Name
}
[IO.File]::WriteAllText((Join-Path $Out 'SHA256SUMS'), (($lines -join "`n") + "`n"))
Remove-Item -Recurse -Force $stageRoot -ErrorAction SilentlyContinue
Write-Host "`nDone: $Out"
Get-ChildItem $Out | ForEach-Object { '{0,10:N0} bytes  {1}' -f $_.Length, $_.Name }
