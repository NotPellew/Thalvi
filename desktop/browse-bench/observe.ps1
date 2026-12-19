# Visible side effects of the Browse lane, run inside the desktop session (desktop.ps1): which window has focus
# before and while Browse types, and screenshots of the whole screen while it works (debugging bar, tab groups).
# Usage: powershell -File observe.ps1 -Lane edge|firefox [-Firefox path\to\firefox.exe]
param([Parameter(Mandatory)][string]$Lane, [string]$Firefox = "")
$B = $PSScriptRoot; Set-Location $B
$env:OPENCODE_BROWSER_HOME = "$B\home"; $env:OPENCODE_BROWSER_PORT = "19997"; $env:OPENCODE_BROWSER_AUTO_UPDATE = "off"
$br = "$B\browse-0.5.1\browse.exe"; $res = "$B\results"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class Fg {
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  public static string Now() {
    var h = GetForegroundWindow(); var s = new StringBuilder(256); GetWindowText(h, s, 256); uint pid; GetWindowThreadProcessId(h, out pid);
    string name = "?"; try { name = System.Diagnostics.Process.GetProcessById((int)pid).ProcessName; } catch {}
    return name + " | " + s.ToString();
  }
}
"@
function Shot($name) {
  $r = [Windows.Forms.SystemInformation]::VirtualScreen
  $bmp = New-Object Drawing.Bitmap $r.Width, $r.Height
  [Drawing.Graphics]::FromImage($bmp).CopyFromScreen($r.Left, $r.Top, 0, 0, $bmp.Size)
  $bmp.Save("$res\observe-$Lane-$name.png"); $bmp.Dispose()
}
$out = "$res\observe-$Lane.txt"
$app = Start-Process python -ArgumentList "fakeapp.py", "18777" -PassThru -WindowStyle Hidden
if ($Lane -eq "edge") {
  $env:OPENCODE_BROWSER_EXTENSION_ORIGINS = "chrome-extension://" + (& "$B\edge.ps1" -Action id)
  & "$B\edge.ps1" -Action start
} else {
  Start-Process $br -ArgumentList "firefox", "--dedicated", "--app", "`"$Firefox`"" -NoNewWindow -RedirectStandardOutput "$res\obs.out" -RedirectStandardError "$res\obs.err"
}
Start-Sleep 8
# `execute` without a tab uses the preferred browser; point it at this lane's browser.
$bid = if ($Lane -eq "edge") { @((& $br status --json | Out-String | ConvertFrom-Json).extension.browsers | Where-Object { $_.connected -and $_.driver -eq "cdp-extension" })[0].id } else { "firefox" }
& $br set browser $bid | Out-Null
# A stand-in for the person's own work: Notepad in front, as when someone talks to Thalvi while using another app.
$npStart = Get-Date; Start-Process notepad; Start-Sleep 2
"before: $([Fg]::Now())" | Tee-Object $out
Shot "1-before"
$code = 'await page.goto("http://127.0.0.1:18777/?log=1"); await page.getByLabel("Search tickets").pressSequentially("backup job fails nightly ".repeat(3)); await page.getByRole("button", { name: "Search" }).click(); await page.getByRole("link", { name: /DEMO-115/ }).click(); return await page.getByRole("heading", { level: 1 }).textContent();'
$code | Set-Content -Encoding utf8 "$res\observe.js"
$job = Start-Process $br -ArgumentList "execute", "--file", "`"$res\observe.js`"" -NoNewWindow -PassThru -RedirectStandardOutput "$res\observe-exec.out"
foreach ($i in 1..8) { Start-Sleep -Milliseconds 750; "during +$($i*750) ms: $([Fg]::Now())" | Tee-Object -Append $out; if ($i -eq 3) { Shot "2-during" } }
$job.WaitForExit(60000) | Out-Null
"after: $([Fg]::Now())" | Tee-Object -Append $out
Shot "3-after"
"result: " + ((Get-Content "$res\observe-exec.out" -Raw) -replace '\s+', ' ') | Tee-Object -Append $out
# Bring the browser forward so the debugging bar, if any, is on screen.
# Only the bench's own browser: the account may have its own Edge or Firefox open.
$wnd = Get-Process msedge, firefox -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 -and $_.MainWindowTitle -match "Fake tracker|DEMO-|Results" } | Select-Object -First 1
if ($wnd) { (New-Object -ComObject WScript.Shell).AppActivate($wnd.Id) | Out-Null; Start-Sleep 1; Shot "4-browser-front" }
# Windows 11 Notepad hands over to another process, so close the window this script opened by its title.
Get-Process Notepad -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -match "^Untitled - Notepad$" -and $_.StartTime -gt $npStart } |
  ForEach-Object { $_.CloseMainWindow() | Out-Null }
if ($Lane -eq "edge") { & "$B\edge.ps1" -Action stop } else { & $br disconnect firefox | Out-Null }
Stop-Process -Id $app.Id
