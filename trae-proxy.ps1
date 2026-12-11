# trae-proxy launcher for Windows.
#
#   powershell -ExecutionPolicy Bypass -File .\trae-proxy.ps1        # checks + build
#   powershell -ExecutionPolicy Bypass -File .\trae-proxy.ps1 -Run   # + start
#
# The proxy reads the Trae IDE sign-in from
# %APPDATA%\Trae CN\User\globalStorage\storage.json (its own "tc" credential
# blob — no keychain/DPAPI involved), so sign in to Trae CN once before
# first run. For keep-alive use Task Scheduler or NSSM.

param([switch]$Run)

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

if (-not $env:PORT) { $env:PORT = '8793' }
if (-not $env:HOST) { $env:HOST = '127.0.0.1' }
if (-not $env:TRAE_PROXY_LOG) { $env:TRAE_PROXY_LOG = Join-Path $PSScriptRoot 'trae-proxy.log' }
# if (-not $env:OPENAI_COMPAT_KEY) { $env:OPENAI_COMPAT_KEY = 'pick-a-secret' }

# --- checks -----------------------------------------------------------------
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    Write-Host 'cargo not found. Install Rust: winget install Rustlang.Rustup' -ForegroundColor Red
    exit 1
}

$ideStore = Join-Path $env:APPDATA 'Trae CN\User\globalStorage\storage.json'
if (-not (Test-Path $ideStore)) {
    Write-Host "Trae CN IDE storage not found at $ideStore" -ForegroundColor Yellow
    Write-Host 'Sign in to Trae CN once, or set TRAE_ACCESS_TOKEN (see README).'
}

# --- build ------------------------------------------------------------------
Write-Host 'Building trae-proxy (release)...'
cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = Join-Path $PSScriptRoot 'target\release\trae-proxy.exe'
Write-Host "Built: $exe"

if ($Run) {
    Write-Host "Starting on http://$($env:HOST):$($env:PORT)/v1 (Ctrl+C to stop)"
    & $exe
} else {
    Write-Host 'Run with -Run to start, e.g.:'
    Write-Host "  powershell -ExecutionPolicy Bypass -File .\trae-proxy.ps1 -Run"
}
