# Cold start of the Edge lane: relay and Edge (dedicated profile, paired extension) both stopped, then started; times
# until the extension is connected and until the first page has loaded. Needs fakeapp.py on 18777.
# Usage: powershell -File edge_cold.ps1 [-Runs 4] [-Headless]   (headed: run inside the desktop session)
param([int]$Runs = 4, [switch]$Headless)
$B = $PSScriptRoot; Set-Location $B
$env:OPENCODE_BROWSER_HOME = "$B\home"; $env:OPENCODE_BROWSER_PORT = "19997"; $env:OPENCODE_BROWSER_AUTO_UPDATE = "off"
$env:OPENCODE_BROWSER_EXTENSION_ORIGINS = "chrome-extension://" + (& "$B\edge.ps1" -Action id)
$br = "$B\browse-0.5.1\browse.exe"
foreach ($k in 1..$Runs) {
  & "$B\edge.ps1" -Action stop
  Get-Process browse -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $br } | Stop-Process -Force; Start-Sleep 3
  $sw = [Diagnostics.Stopwatch]::StartNew()
  Start-Process $br -ArgumentList "serve" -NoNewWindow -RedirectStandardOutput "$B\results\serve.out" -RedirectStandardError "$B\results\serve.err" | Out-Null
  if ($Headless) { & "$B\edge.ps1" -Action start -Headless } else { & "$B\edge.ps1" -Action start }
  $spawned = $sw.ElapsedMilliseconds; $bid = $null
  while (-not $bid -and $sw.ElapsedMilliseconds -lt 30000) {
    try {
      $s = & $br status --json 2>$null | Out-String | ConvertFrom-Json
      $bid = @($s.extension.browsers | Where-Object { $_.connected -and $_.driver -eq "cdp-extension" })[0].id
    } catch {}
    if (-not $bid) { Start-Sleep -Milliseconds 100 }
  }
  $connected = $sw.ElapsedMilliseconds
  $o = & $br navigate "http://127.0.0.1:18777/?delay=0" --browser $bid | Out-String
  $navigated = $sw.ElapsedMilliseconds
  $ok = $o -match '"navigated": true'
  "{`"run`":$k,`"relay_and_edge_spawn`":$spawned,`"extension_connected`":$connected,`"first_navigate_done`":$navigated,`"ok`":$($ok.ToString().ToLower())}" |
    Tee-Object -Append "$B\results\edge-cold.jsonl"
}
& "$B\edge.ps1" -Action stop
