$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'dev-windows-processes.ps1')
$Root = 'C:\Source With Spaces\keeper'
$Debug = "$Root\target\x86_64-pc-windows-msvc\debug"
function Check-Process($Exe, $Name, $Command, $Expected) {
    $Actual = Test-VibeDevProcess ([pscustomobject]@{ ExecutablePath=$Exe; Name=$Name; CommandLine=$Command }) $Root $Debug
    if ($Actual -ne $Expected) { throw "Wrong ownership classification: $Exe / $Command" }
}
Check-Process "$Debug\vibe-service.exe" 'vibe-service.exe' '' $true
Check-Process "$Debug\VIBE-DESKTOP.EXE" 'vibe-desktop.exe' '' $true
Check-Process 'C:\Installed\vibe-service.exe' 'vibe-service.exe' '' $false
Check-Process "$Root-other\target\x86_64-pc-windows-msvc\debug\vibe-service.exe" 'vibe-service.exe' '' $false
Check-Process "$Debug\vibe-terminal-host.exe" 'vibe-terminal-host.exe' '' $false
Check-Process 'C:\node.exe' 'node.exe' "node `"$Root\apps\web\node_modules\.bin\..\vite\bin\vite.js`" --host 127.0.0.1" $true
Check-Process 'C:\node.exe' 'node.exe' "node `"$Root\apps\web\node_modules\.bin\\..\vite\bin\vite.js`" --host 127.0.0.1" $true
Check-Process 'C:\node.exe' 'node.exe' "node `"$Root\apps\web\node_modules\@tauri-apps\cli\tauri.js`" dev" $true
Check-Process 'C:\node.exe' 'node.exe' "node `"$Root-other\apps\web\node_modules\vite\bin\vite.js`"" $false
Check-Process 'C:\node.exe' 'node.exe' "node `"$Root\apps\web\node_modules\vite\bin\vite.js.backup`"" $false
Check-Process 'C:\node.exe' 'node.exe' 'node C:\tools\codex.js' $false

# Use an isolated real pipe: endpoint ownership must fail closed, without killing its server.
$PipeName = "vibe-dev-test-$PID"
$Server = [IO.Pipes.NamedPipeServerStream]::new($PipeName, [IO.Pipes.PipeDirection]::InOut, 1, [IO.Pipes.PipeTransmissionMode]::Byte, [IO.Pipes.PipeOptions]::Asynchronous)
try {
    $Waiting = $Server.BeginWaitForConnection($null, $null)
    $Rejected = $false
    try { Assert-VibeDevEndpointFree $PipeName } catch {
        if ($_.Exception.Message -notmatch "occupied by PID $PID ") { throw }
        $Rejected = $true
    }
    if (-not $Rejected) { throw 'Occupied endpoint was accepted' }
    $Server.EndWaitForConnection($Waiting)
    Get-Process -Id $PID | Out-Null
} finally { $Server.Dispose() }
Assert-VibeDevEndpointFree $PipeName
Write-Host 'PASS: 11 process ownership cases; real occupied/free pipe; server survives.'
