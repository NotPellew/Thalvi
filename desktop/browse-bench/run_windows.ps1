# Runs the Browse lane benchmark on Windows for one browser. Everything lives next to this script:
#   browse-0.5.1\browse.exe   native binary from the npm package @opencode/browse-windows-x64@0.5.1 (sha512-checked)
#   home\                     isolated relay home (OPENCODE_BROWSER_HOME)
#   results\                  JSONL per run plus the printed summaries
# Usage: powershell -File run_windows.ps1 -Lane LANE [-Firefox path\to\firefox.exe] [-Runs 12] [-Only MODE]
#   firefox-headless, firefox: Browse starts a dedicated Firefox profile over WebDriver BiDi itself.
#   edge-headless / edge: start Edge (headless / in a window) on the dedicated profile (edge.ps1). Both need the
#   extension paired first (edge.ps1 -Action pair). Headed lanes must run inside the desktop session (desktop.ps1).
param([Parameter(Mandatory)][string]$Lane, [string]$Firefox = "", [int]$Runs = 12, [string]$Only = "")
$ErrorActionPreference = "Continue"
$B = $PSScriptRoot; Set-Location $B
# 19997: pinned, off the default 19988, and inside the ports the extension probes (19988, 19990-19997).
$env:OPENCODE_BROWSER_HOME = "$B\home"; $env:OPENCODE_BROWSER_PORT = "19997"; $env:OPENCODE_BROWSER_AUTO_UPDATE = "off"
$env:BROWSE = "$B\browse-0.5.1\browse.exe"; $br = $env:BROWSE
$res = "$B\results"; New-Item -ItemType Directory -Force $res | Out-Null
$edgeLane = $Lane -like "edge*"
if ($edgeLane) {
  # The relay accepts only the store extension's origin by default; the unpacked one has a path-derived id.
  $env:OPENCODE_BROWSER_EXTENSION_ORIGINS = "chrome-extension://" + (& "$B\edge.ps1" -Action id)
  if ($Lane -eq "edge-headless") { & "$B\edge.ps1" -Action start -Headless } else { & "$B\edge.ps1" -Action start }
}
$app = Start-Process python -ArgumentList "fakeapp.py", "18777" -PassThru -WindowStyle Hidden
Start-Sleep 1

function Quiet([string[]]$a) {
  # The relay and browsers that browse starts inherit stdout: never pipe these calls, or the pipe never closes.
  $p = Start-Process $br -ArgumentList $a -NoNewWindow -PassThru -RedirectStandardOutput "$res\last.out" -RedirectStandardError "$res\last.err"
  $p.WaitForExit(60000) | Out-Null
}
function Browsers { @((& $br status --json | Out-String | ConvertFrom-Json).extension.browsers | Where-Object connected) }
function Connected {
  $want = if ($edgeLane) { "cdp-extension" } else { "webdriver-bidi" }
  @(Browsers | Where-Object driver -eq $want).Count -gt 0
}
function Connect {
  # After a relay restart the relay reconnects the browser it drove before; start it ourselves only if it doesn't.
  for ($i = 0; $i -lt 20; $i++) {
    if (Connected) { return }
    if ($Lane -eq "firefox-headless" -and $i % 4 -eq 3) { Quiet @("firefox", "--headless", "--app", "`"$Firefox`"") }
    elseif ($Lane -eq "firefox" -and $i % 4 -eq 3) { Quiet @("firefox", "--dedicated", "--app", "`"$Firefox`"") }
    Start-Sleep 1
  }
  throw "no browser connected"
}
function Bench($mode, $n, $d, $arg = "") {
  $tag = "$Lane-h$($env:OPENCODE_BROWSER_HUMAN_INPUT)-$mode$arg-d$d"
  python bench_browse.py $mode $n $d "$res\$tag.jsonl" $arg 2>&1 | Tee-Object -Append "$res\summary-$Lane.txt"
}

foreach ($human in "on", "off") {
  $env:OPENCODE_BROWSER_HUMAN_INPUT = $human
  Quiet @("restart")                # the relay reads human-like input from its environment
  Connect
  if ($edgeLane) {
    Quiet @("disconnect", "firefox")
    $env:BROWSE_BROWSER = (Browsers | Where-Object driver -eq "cdp-extension" | Select-Object -First 1).id
    Quiet @("set", "browser", $env:BROWSE_BROWSER)
    $flag = if ($human -eq "on") { "true" } else { "false" }
    & $br settings --json "{\`"set\`":{\`"humanInput\`":$flag}}" | Out-Null
    & $br settings 2>&1 | Select-String humanInput | Out-File -Append "$res\summary-$Lane.txt"
  } else {
    $env:BROWSE_BROWSER = "firefox"
    Quiet @("set", "browser", "firefox")   # `execute` without a tab uses the preferred browser, which may be Edge
  }
  "== $Lane human-like input $human  $(Get-Date -Format s)" | Tee-Object -Append "$res\summary-$Lane.txt"
  python bench_browse.py exec 2 0 "$res\warmup.jsonl" | Out-Null
  if (-not $Only -or $Only -eq "noop") { Bench noop 20 0 }
  foreach ($d in 0, 300) {
    if (-not $Only -or $Only -eq "exec") { Bench exec $Runs $d }
    if (-not $Only -or $Only -eq "cli") { Bench cli $Runs $d }
  }
  if (-not $Only -or $Only -eq "stop") { Bench stop 5 0 kill; Bench stop 5 0 close }
  if (-not $Only -or $Only -eq "correction") { Bench correction 5 0 wait; Bench correction 5 0 kill; Bench correction 5 0 close }
}
Stop-Process -Id $app.Id
if ($edgeLane) { & "$B\edge.ps1" -Action stop }
