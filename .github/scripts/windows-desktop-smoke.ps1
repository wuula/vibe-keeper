param(
  [Parameter(Mandatory = $true)]
  [string]$Executable
)

$ErrorActionPreference = "Stop"
$resolvedExecutable = (Resolve-Path $Executable).Path
$desktopProcess = $null

try {
  $desktopProcess = Start-Process -FilePath $resolvedExecutable -PassThru
  $ready = $false

  for ($attempt = 0; $attempt -lt 30; $attempt++) {
    Start-Sleep -Milliseconds 500
    $desktopProcess.Refresh()
    if ($desktopProcess.HasExited) {
      throw "Vibe Keeper exited before creating a window (exit code $($desktopProcess.ExitCode))."
    }
    if ($desktopProcess.MainWindowHandle -ne 0 -and $desktopProcess.MainWindowTitle -eq "Vibe Keeper") {
      $ready = $true
      break
    }
  }

  if (-not $ready) {
    throw "Vibe Keeper did not create its WebView2 window within 15 seconds."
  }

  Write-Output "Windows desktop smoke passed (PID $($desktopProcess.Id))."
}
finally {
  if ($null -ne $desktopProcess -and -not $desktopProcess.HasExited) {
    Stop-Process -Id $desktopProcess.Id
    Wait-Process -Id $desktopProcess.Id -ErrorAction SilentlyContinue
  }
}
