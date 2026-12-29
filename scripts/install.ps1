<#
Install pf (Pocketful CLI) on Windows.
  $env:PF_REPO         GitHub repo (default pocketful-tech/pocketful-cli)
  $env:PF_VERSION      version without the pf-v prefix (default: latest pf-v* release)
  $env:PF_INSTALL_DIR  install directory (default %LOCALAPPDATA%\pf\bin)
  $env:PF_NO_LAUNCH    set to skip the "sign in now?" question at the end
  $env:GITHUB_TOKEN    optional; raises the GitHub API rate limit
#>
Write-Host 'Installing Pocketful CLI (pf) ...'
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$repo = if ($env:PF_REPO) { $env:PF_REPO } else { 'pocketful-tech/pocketful-cli' }
$version = $env:PF_VERSION
$dir = if ($env:PF_INSTALL_DIR) { $env:PF_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'pf\bin' }
$token = if ($env:GITHUB_TOKEN) { $env:GITHUB_TOKEN } else { $env:GH_TOKEN }
$api = "https://api.github.com/repos/$repo"

# Throw, never exit: under `irm | iex` this runs in the caller's session, and exit would close their window.
function Fail($m) { throw "pf install failed: $m" }

$arch = $env:PROCESSOR_ARCHITEW6432
if (-not $arch) { $arch = $env:PROCESSOR_ARCHITECTURE }
switch ($arch) {
  'AMD64' { $target = 'x86_64-pc-windows-msvc' }
  'ARM64' { $target = 'aarch64-pc-windows-msvc' }
  default { Fail "unsupported architecture: $arch" }
}

$headers = @{ 'User-Agent' = 'pf-installer' }
if ($token) { $headers['Authorization'] = "Bearer $token" }

if (-not $version) {
  Write-Host "Looking up the latest pf release in $repo ..."
  try { $rels = Invoke-RestMethod -UseBasicParsing -Headers $headers -Uri "$api/releases?per_page=50" }
  catch { Fail "could not list releases (rate limited? set GITHUB_TOKEN): $($_.Exception.Message)" }
  $rel = $rels | Where-Object { $_.tag_name -like 'pf-v*' -and -not $_.draft } | Select-Object -First 1
  if (-not $rel) { Fail "no pf-v* release found in $repo" }
  $version = $rel.tag_name.Substring(4)
}
$version = $version -replace '^pf-v', '' -replace '^v', ''
$tag = "pf-v$version"
$archive = "pf-$version-$target.zip"

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("pf-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
  function Get-Asset($name, $out) {
    if ($token) {
      $r = Invoke-RestMethod -UseBasicParsing -Headers $headers -Uri "$api/releases/tags/$tag"
      $a = $r.assets | Where-Object { $_.name -eq $name } | Select-Object -First 1
      if (-not $a) { Fail "asset $name not found in release $tag" }
      $h = $headers.Clone(); $h['Accept'] = 'application/octet-stream'
      Invoke-WebRequest -UseBasicParsing -Headers $h -Uri $a.url -OutFile $out
    } else {
      Invoke-WebRequest -UseBasicParsing -Headers $headers -Uri "https://github.com/$repo/releases/download/$tag/$name" -OutFile $out
    }
  }

  Write-Host "Downloading $archive ..."
  try { Get-Asset $archive (Join-Path $tmp $archive) } catch { Fail "could not download ${archive}: $($_.Exception.Message)" }
  try { Get-Asset 'SHA256SUMS' (Join-Path $tmp 'SHA256SUMS') } catch { Fail "could not download SHA256SUMS: $($_.Exception.Message)" }

  $line = Get-Content (Join-Path $tmp 'SHA256SUMS') | Where-Object { $_ -match "^\s*([0-9a-fA-F]{64})\s+\*?$([regex]::Escape($archive))\s*$" } | Select-Object -First 1
  if (-not $line) { Fail "$archive is not listed in SHA256SUMS" }
  $expected = ($line.Trim() -split '\s+')[0].ToLower()
  $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $tmp $archive)).Hash.ToLower()
  if ($expected -ne $actual) { Fail "checksum mismatch for $archive (expected $expected, got $actual); not installing" }
  Write-Host "Checksum OK ($actual)"

  Expand-Archive -Path (Join-Path $tmp $archive) -DestinationPath $tmp -Force
  $exe = Join-Path $tmp "pf-$version-$target\pf.exe"
  if (-not (Test-Path $exe)) { Fail 'archive does not contain pf.exe' }

  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  $dest = Join-Path $dir 'pf.exe'
  try { Copy-Item $exe $dest -Force } catch { Fail "could not write $dest (is pf running?): $($_.Exception.Message)" }
  Write-Host "Installed $(& $dest --version) to $dest"
} finally {
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$parts = @(); if ($userPath) { $parts = $userPath -split ';' | Where-Object { $_ } }
if ($parts -notcontains $dir) {
  [Environment]::SetEnvironmentVariable('Path', (($parts + $dir) -join ';'), 'User')
  $env:Path = "$env:Path;$dir"
  Write-Host "Added $dir to your user PATH. Open a new terminal for it to take effect everywhere."
}
# Offer to sign in right away: the terminal opens on the sign-in screen (QR code or password, then MPIN).
$canAsk = [Environment]::UserInteractive -and -not $env:PF_NO_LAUNCH -and -not [Console]::IsInputRedirected -and -not [Console]::IsOutputRedirected
if ($canAsk) {
  $answer = Read-Host 'Sign in and open Pocketful CLI now? [Y/n]'
  if ($answer -notmatch '^\s*n') { & (Join-Path $dir 'pf.exe') tui }
}
Write-Host "Run 'pf' any time to open the terminal, or 'pf --help' for commands."
