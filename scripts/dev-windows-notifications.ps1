# Dot-source from the Windows development composition entry; no notification policy changes.
function Register-VibeDevNotifications {
    param(
        [Parameter(Mandatory = $true)][string]$RepoRoot,
        [string]$RegistrationRoot = 'HKCU:\Software\Classes\AppUserModelId'
    )
    $ConfigPath = Join-Path $RepoRoot 'apps/desktop/src-tauri/tauri.dev.conf.json'
    $Config = Get-Content -LiteralPath $ConfigPath -Raw | ConvertFrom-Json
    if ($Config.identifier -cne 'local.vibe-keeper.desktop.dev' -or $Config.productName -cne 'Vibe Keeper Dev') {
        throw 'Windows dev notifications require the Vibe Keeper Dev identity.'
    }
    $Icon = Join-Path $RepoRoot 'apps/desktop/src-tauri/icons/icon.ico'
    if (-not (Test-Path -LiteralPath $Icon -PathType Leaf)) {
        throw 'Windows dev notification icon is missing.'
    }
    $Icon = (Resolve-Path -LiteralPath $Icon).ProviderPath
    $Key = Join-Path $RegistrationRoot $Config.identifier
    if (-not (Test-Path -LiteralPath $Key)) {
        New-Item -Path $Key -Force -ErrorAction Stop | Out-Null
    }
    New-ItemProperty -LiteralPath $Key -Name DisplayName -Value $Config.productName -PropertyType String -Force -ErrorAction Stop | Out-Null
    New-ItemProperty -LiteralPath $Key -Name IconUri -Value $Icon -PropertyType String -Force -ErrorAction Stop | Out-Null
}
