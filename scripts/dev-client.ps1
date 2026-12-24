# Windows PowerShell 5.1 compatible. All environment changes remain in this process.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$RepoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
Set-Location $RepoRoot
$env:PATH = "$(Join-Path $env:USERPROFILE '.cargo\bin');$env:PATH"

function Invoke-Checked {
    param([string]$Program, [string[]]$Arguments)
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program failed (exit $LASTEXITCODE)" }
}

# A regular PowerShell window need not already be a VS developer prompt.
if (-not (Get-Command cl.exe -ErrorAction SilentlyContinue)) {
    $VsWhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $VsWhere)) {
        throw 'Install Visual Studio Build Tools with Desktop development with C++, or use its x64 Native Tools prompt.'
    }
    $VsRoot = & $VsWhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (-not $VsRoot) { throw 'Visual Studio C++ x64 tools were not found.' }
    $VcVars = Join-Path $VsRoot 'VC\Auxiliary\Build\vcvarsall.bat'
    $VcEnvironment = & cmd.exe /d /s /c "`"`"$VcVars`" x64 >nul && set`""
    if ($LASTEXITCODE -ne 0) { throw 'Unable to initialize Visual Studio C++ tools.' }
    foreach ($Line in $VcEnvironment) {
        if ($Line -match '^([^=]+)=(.*)$') { [Environment]::SetEnvironmentVariable($Matches[1], $Matches[2], 'Process') }
    }
}
Invoke-Checked 'cargo.exe' @('--version')
Invoke-Checked 'node.exe' @('--version')
if (-not (Test-Path 'apps/web/node_modules/.bin/tauri.cmd')) {
    Invoke-Checked 'npm.cmd' @('--prefix', 'apps/web', 'ci')
}

$Target = if ($env:CARGO_BUILD_TARGET) { $env:CARGO_BUILD_TARGET } else { 'x86_64-pc-windows-msvc' }
if ($Target -ne 'x86_64-pc-windows-msvc') { throw "Windows dev currently requires x86_64-pc-windows-msvc (also works with x64 tools on ARM Windows); got $Target" }
$TargetRoot = if ($env:CARGO_TARGET_DIR) { [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR) } else { Join-Path $RepoRoot 'target' }
$env:CARGO_TARGET_DIR = $TargetRoot
$DebugRoot = Join-Path $TargetRoot "$Target\debug"
$Service = Join-Path $DebugRoot 'vibe-service.exe'
$Desktop = Join-Path $DebugRoot 'vibe-desktop.exe'

. (Join-Path $PSScriptRoot 'dev-windows-processes.ps1')

function Stop-CheckoutProcesses {
    foreach ($Process in Get-CimInstance Win32_Process) {
        if (Test-VibeDevProcess $Process $RepoRoot $DebugRoot) {
            Stop-Process -Id $Process.ProcessId -Force -ErrorAction Stop
        }
    }
}

Stop-CheckoutProcesses
Assert-VibeDevEndpointFree
# Also build embedded phone assets. Desktop itself reads Vite and supports HMR.
Invoke-Checked 'npm.cmd' @('--prefix', 'apps/web', 'run', 'build')
Invoke-Checked 'cargo.exe' @('build', '--target', $Target, '-p', 'vibe-service', '-p', 'vibe-terminal-host', '-p', 'vibe-cli')
$Metadata = & cargo.exe metadata --no-deps --format-version 1
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$Version = (($Metadata | ConvertFrom-Json).packages | Where-Object name -eq 'vibe-terminal-host').version
if (-not $Version) { throw 'Terminal Host version is missing.' }
[IO.File]::Copy((Join-Path $DebugRoot 'vibe-terminal-host.exe'), (Join-Path $DebugRoot "vibe-terminal-host-$Version.exe"), $true)

# Match ADR0132: an old Desktop could have restarted its Service during the build.
Stop-CheckoutProcesses
Assert-VibeDevEndpointFree
. (Join-Path $PSScriptRoot 'dev-windows-notifications.ps1')
Register-VibeDevNotifications -RepoRoot $RepoRoot
$env:VIBE_SERVICE_BIN = $Service
Set-Location (Join-Path $RepoRoot 'apps/desktop')
Write-Host 'Starting Vibe Keeper Dev. Frontend: HMR; Desktop Rust: Tauri watcher; Service: rerun npm run dev:client.'
Invoke-Checked 'npm.cmd' @('--prefix', '../web', 'exec', 'tauri', '--', 'dev', '--target', $Target, '--config', (Join-Path $PSScriptRoot '../apps/desktop/src-tauri/tauri.dev.conf.json'))
