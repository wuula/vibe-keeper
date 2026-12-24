$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'dev-windows-notifications.ps1')
$Fixture = Join-Path ([IO.Path]::GetTempPath()) ('Vibe Notification Test ' + [guid]::NewGuid())
$Root = 'HKCU:\Software\VibeKeeper\NotificationTests\' + [guid]::NewGuid()
$Key = Join-Path $Root 'local.vibe-keeper.desktop.dev'
try {
    $App = Join-Path $Fixture 'apps/desktop/src-tauri'
    New-Item -ItemType Directory -Path (Join-Path $App 'icons') -Force | Out-Null
    $Config = Join-Path $App 'tauri.dev.conf.json'
    '{"identifier":"local.vibe-keeper.desktop","productName":"Vibe Keeper"}' | Set-Content $Config
    $Rejected = $false
    try { Register-VibeDevNotifications $Fixture $Root } catch { $Rejected = $true }
    if (-not $Rejected -or (Test-Path $Root)) { throw 'Release identity accepted or registration mutated.' }
    '{"identifier":"local.vibe-keeper.desktop.dev","productName":"Vibe Keeper Dev"}' | Set-Content $Config
    $Rejected = $false
    try { Register-VibeDevNotifications $Fixture $Root } catch { $Rejected = $true }
    if (-not $Rejected -or (Test-Path $Root)) { throw 'Missing icon accepted or registration mutated.' }
    [IO.File]::WriteAllBytes((Join-Path $App 'icons/icon.ico'), [byte[]]@(0,0,1,0))
    Register-VibeDevNotifications $Fixture $Root
    $First = Get-ItemProperty $Key
    if ($First.DisplayName -ne 'Vibe Keeper Dev' -or $First.IconUri -ne (Join-Path $App 'icons/icon.ico')) { throw 'Dev metadata mismatch.' }
    New-ItemProperty $Key -Name PreservedValue -Value 'keep' -PropertyType String | Out-Null
    Register-VibeDevNotifications $Fixture $Root
    if ((Get-ItemProperty $Key).PreservedValue -ne 'keep') { throw 'Repeat registration lost an unrelated value.' }
    Write-Host 'PASS: release identity rejected; missing icon rejected; spaced icon path; repeat registration preserves values.'
} finally {
    if (Test-Path $Root) { Remove-Item $Root -Recurse -Force }
    if (Test-Path $Fixture) { Remove-Item $Fixture -Recurse -Force }
}
