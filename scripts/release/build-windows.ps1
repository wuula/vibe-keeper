$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "../..")).Path
Set-Location $RepoRoot

if (-not [string]::IsNullOrWhiteSpace((git status --porcelain))) {
    throw "release preflight failed: worktree must be clean"
}

$Commit = (git rev-parse HEAD).Trim()
$Target = "x86_64-pc-windows-msvc"
$env:VIBE_BUILD_COMMIT = $Commit
$env:VIBE_RELEASE_TARGET = $Target
$env:VIBE_RELEASE_ARCH = "x86_64"
$BundleConfig = node scripts/release/config-overlay.mjs
if ($LASTEXITCODE -ne 0) { throw "release bundle overlay generation failed" }
$HostName = node scripts/release/config-overlay.mjs --host-name
if ($LASTEXITCODE -ne 0) { throw "release Host name generation failed" }
$BundleConfigPath = Join-Path ([IO.Path]::GetTempPath()) "vibe-keeper-release-config-$PID.json"
[IO.File]::WriteAllText($BundleConfigPath, $BundleConfig, [Text.UTF8Encoding]::new($false))
try {
    npm --prefix apps/web exec tauri -- build --ci --target $Target `
        --config apps/desktop/src-tauri/tauri.release.windows.conf.json `
        --config $BundleConfigPath
    if ($LASTEXITCODE -ne 0) { throw "Tauri Windows release build failed" }
} finally {
    Remove-Item -LiteralPath $BundleConfigPath -Force -ErrorAction SilentlyContinue
}

$ReleaseRoot = Join-Path $RepoRoot "target/$Target/release"
$Installers = @(Get-ChildItem (Join-Path $ReleaseRoot "bundle/nsis") -Filter "*.exe")
if ($Installers.Count -ne 1) {
    throw "release build failed: expected exactly one NSIS installer, found $($Installers.Count)"
}
$Installer = $Installers[0]
$SidecarRoot = Join-Path $RepoRoot "apps/desktop/src-tauri/binaries"
$PackagedDesktop = Join-Path $ReleaseRoot "packaged/vibe-desktop.exe"
node scripts/release/stage-windows-desktop.mjs `
    (Join-Path $ReleaseRoot "vibe-desktop.exe") $PackagedDesktop
if ($LASTEXITCODE -ne 0) { throw "NSIS Desktop staging failed" }
$Components = @{
    cli = Join-Path $SidecarRoot "vibe-keeper-$Target.exe"
    desktop = $PackagedDesktop
    service = Join-Path $SidecarRoot "vibe-service-$Target.exe"
    terminal_host = Join-Path $SidecarRoot "$HostName-$Target.exe"
}
$Manifest = Join-Path $ReleaseRoot "release-manifest-windows.json"
node scripts/release/manifest.mjs create `
    --root $RepoRoot `
    --platform windows `
    --target $Target `
    --output $Manifest `
    --component "desktop=$($Components.desktop)" `
    --component "service=$($Components.service)" `
    --component "cli=$($Components.cli)" `
    --component "terminal_host=$($Components.terminal_host)" `
    --artifact "nsis=$($Installer.FullName)"
if ($LASTEXITCODE -ne 0) { throw "release manifest creation failed" }
node scripts/release/manifest.mjs verify `
    --root $RepoRoot `
    --manifest $Manifest
if ($LASTEXITCODE -ne 0) { throw "release manifest verification failed" }

Write-Output "Windows unsigned preview release verified at $ReleaseRoot"
