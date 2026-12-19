# Starts Edge on a dedicated, disposable profile with the unpacked browse extension, and pairs it with the isolated
# relay. Lives next to run_windows.ps1; expects ext\browse-extension-0.5.1\ (release zip, sha256 from SHA256SUMS).
# Usage: powershell -File edge.ps1 -Action id|start|pair|stop [-Headless]
#   id           print the unpacked extension's id
#   start        launch Edge on the dedicated profile (run inside the desktop session for a visible window; from SSH
#                use desktop.ps1)
#   pair         get a one-time code from the relay, hand it to the extension through relay-pairing.json, restart Edge
#   stop         close the Edge this script started (and only that one: the account may run its own Edge)
#   -Headless    start Edge headless (for checks without a desktop; no window, no debugging bar)
param([Parameter(Mandatory)][string]$Action, [switch]$Headless)
$B = $PSScriptRoot
$env:OPENCODE_BROWSER_HOME = "$B\home"; $env:OPENCODE_BROWSER_PORT = "19997"; $env:OPENCODE_BROWSER_AUTO_UPDATE = "off"
$br = "$B\browse-0.5.1\browse.exe"
$edge = "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
$profileDir = "$B\edge-profile"; $ext = "$B\ext\browse-extension-0.5.1"

function Launch([string[]]$urls) {
  $flags = @("--user-data-dir=`"$profileDir`"", "--no-first-run", "--no-default-browser-check", "--hide-crash-restore-bubble",
    "--load-extension=`"$ext`"") + $(if ($Headless) { @("--headless=new") } else { @() }) + $urls
  # A new --user-data-dir makes the launched process this profile's browser process; remember it to stop only it.
  $p = Start-Process $edge -ArgumentList $flags -PassThru
  "$($p.Id) $($p.StartTime.Ticks)" | Set-Content "$B\results\edge.pid"
}

function StopOurs {
  $pidFile = "$B\results\edge.pid"
  if (Test-Path $pidFile) {
    # Ask the browser process to close (without /T, which Windows refuses while children run); force only leftovers.
    $id, $started = (Get-Content $pidFile) -split " "
    # Windows reuses PIDs: act only while the process is still the one we started.
    $ours = { $p = Get-Process -Id $id -ErrorAction SilentlyContinue; $p -and $p.StartTime.Ticks -eq $started }
    if (& $ours) { taskkill /PID $id 2>&1 | Out-Null; Start-Sleep 3 }
    if (& $ours) { taskkill /PID $id /T /F 2>&1 | Out-Null }
    Remove-Item $pidFile
    Start-Sleep 2
  }
}

function ExtensionId {
  # Chromium names an unpacked extension after its path: SHA-256 of the UTF-16LE path (drive letter upper-case),
  # first 32 hex digits mapped 0-f -> a-p.
  $path = (Resolve-Path $ext).Path; $path = $path.Substring(0, 1).ToUpper() + $path.Substring(1)
  $hash = [Security.Cryptography.SHA256]::Create().ComputeHash([Text.Encoding]::Unicode.GetBytes($path))
  -join ($hash[0..15] | ForEach-Object { [char](97 + ($_ -shr 4)); [char](97 + ($_ -band 15)) })
}

New-Item -ItemType Directory -Force "$B\results" | Out-Null
$env:OPENCODE_BROWSER_EXTENSION_ORIGINS = "chrome-extension://" + (ExtensionId)

switch ($Action) {
  "id" { ExtensionId }
  "start" { Launch @("about:blank") }
  "pair" {
    $id = ExtensionId
    $log = "$B\results\pair.out"
    $job = Start-Process $br -ArgumentList "pair", "--wait-seconds", "120" -NoNewWindow -PassThru -RedirectStandardOutput $log
    $code = $null
    for ($i = 0; $i -lt 50 -and -not $code; $i++) {
      Start-Sleep -Milliseconds 200
      $m = Select-String -Path $log -Pattern '\b[A-Z0-9]{4}-[A-Z0-9]{4}\b' -ErrorAction SilentlyContinue | Select-Object -First 1
      if ($m) { $code = $m.Matches[0].Value }
    }
    if (-not $code) { throw "no pairing code" }
    # The unpacked extension reads relay-pairing.json from its own folder when it starts (as `browse firefox --ext-dir`
    # does for Firefox), so pairing needs no click: write it, then restart this profile's Edge.
    @{ code = $code; port = [int]$env:OPENCODE_BROWSER_PORT } | ConvertTo-Json | Set-Content -Encoding ascii "$ext\relay-pairing.json"
    StopOurs
    Launch @("about:blank")
    $job.WaitForExit(120000) | Out-Null
    Remove-Item "$ext\relay-pairing.json"
    StopOurs   # leave no Edge running: the next start must own the profile, or its PID is a short-lived launcher's
    "extension $id; pair exit $($job.ExitCode)"
  }
  "stop" { StopOurs }
}
