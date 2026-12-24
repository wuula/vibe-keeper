function Test-VibeDevProcess {
    param($Process, [string]$RepoRoot, [string]$DebugRoot)
    foreach ($Name in @('vibe-service.exe', 'vibe-desktop.exe')) {
        if ($Process.ExecutablePath -and $Process.ExecutablePath -ieq (Join-Path $DebugRoot $Name)) { return $true }
    }
    # npm's Windows shims can retain the .bin/../ spelling in the node command.
    if ($Process.Name -ine 'node.exe' -or -not $Process.CommandLine) { return $false }
    $Command = [regex]::Replace($Process.CommandLine.Replace('/', '\'), '\\{2,}', '\')
    foreach ($Entry in @('vite\bin\vite.js', '@tauri-apps\cli\tauri.js')) {
        foreach ($Prefix in @('apps\web\node_modules\', 'apps\web\node_modules\.bin\..\')) {
            $Script = Join-Path $RepoRoot "$Prefix$Entry"
            # Require a complete command argument, never a checkout-name prefix match.
            if ($Command -match ('(?:^|[\s"])' + [regex]::Escape($Script) + '(?:[\s"]|$)')) { return $true }
        }
    }
    return $false
}

if (-not ('VibeDevPipeOwner' -as [type])) {
    Add-Type @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class VibeDevPipeOwner {
    [DllImport("kernel32.dll", SetLastError=true)]
    public static extern bool GetNamedPipeServerProcessId(SafePipeHandle pipe, out uint pid);
}
'@
}

function Assert-VibeDevEndpointFree {
    param([string]$PipeName = 'vibe-keeper-service-v1')
    $Pipe = [IO.Pipes.NamedPipeClientStream]::new('.', $PipeName, [IO.Pipes.PipeDirection]::InOut)
    try {
        try { $Pipe.Connect(250) } catch [TimeoutException] {
            if (Test-Path -LiteralPath "\\.\pipe\$PipeName") { throw 'Service endpoint is busy. Development startup stopped.' }
            return
        }
        [uint32]$ServerProcessId = 0
        if (-not [VibeDevPipeOwner]::GetNamedPipeServerProcessId($Pipe.SafePipeHandle, [ref]$ServerProcessId)) {
            throw 'Cannot identify the running Service. Development startup stopped.'
        }
        $Owner = Get-Process -Id $ServerProcessId -ErrorAction Stop
        throw "Service endpoint is occupied by PID $ServerProcessId ($($Owner.Path)). Close that Vibe Keeper and stop its Service normally before starting dev. No installed Service was terminated."
    } finally { $Pipe.Dispose() }
}
